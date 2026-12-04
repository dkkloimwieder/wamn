//! Database constraints and application principal boundaries.

use std::fmt::Write as _;

use sqlx::{Row as _, postgres::types::Oid};
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::{record_history_sql, transaction_identity_sql};
use wamn_test_infrastructure::{
    containers::Postgres,
    database,
    identity::{self, transaction},
};

const WRONG_APP_PASSWORD: &str = "other-test-app-password";

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn project_functions_deny_public_execute_before_grants() {
    use crate::project_setup::{PROJECT_MIGRATIONS, apply_project_migrations};

    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let name = "project_function_privileges";
    let url = database::bootstrap_project(&postgres, name).await.unwrap();
    let mut owner = wamn_postgres::connect(url.as_str()).await.unwrap();
    let mut observer = database::observer(&postgres, name).await.unwrap();
    let existing_oids: Vec<Oid> = sqlx::query_scalar("SELECT oid FROM pg_catalog.pg_proc")
        .fetch_all(&mut observer)
        .await
        .unwrap();

    apply_project_migrations(&mut owner, PROJECT_MIGRATIONS)
        .await
        .unwrap();

    let functions: Vec<(String, bool)> = sqlx::query_as(
        "SELECT p.oid::regprocedure::text, EXISTS (
             SELECT FROM aclexplode(COALESCE(p.proacl, acldefault('f', p.proowner)))
             WHERE grantee = 0 AND privilege_type = 'EXECUTE'
         )
         FROM pg_catalog.pg_proc p
         WHERE p.oid <> ALL($1::oid[]) AND p.prokind <> 'p'
         ORDER BY 1",
    )
    .bind(existing_oids)
    .fetch_all(&mut observer)
    .await
    .unwrap();

    assert!(!functions.is_empty(), "project setup must create functions");
    let public_functions: Vec<_> = functions
        .into_iter()
        .filter_map(|(name, public)| public.then_some(name))
        .collect();
    assert!(
        public_functions.is_empty(),
        "PUBLIC can execute functions before step 4: {public_functions:?}"
    );
}

#[test]
fn numbering_set_sql_matches_registered_operation_names_without_versions() {
    use crate::project_setup::PROJECT_MIGRATIONS;
    use wamn_routes::{HostOperation, HostRouteSet};

    let migrations = PROJECT_MIGRATIONS;
    for (function, route) in [
        ("set_counter", HostOperation::NumberCounterSet),
        ("set_pattern", HostOperation::NumberSequenceSet),
    ] {
        let declaration = format!("CREATE OR REPLACE FUNCTION platform.{function}(");
        let body = migrations
            .iter()
            .find_map(|migration| {
                migration
                    .sql
                    .as_str()
                    .split_once(declaration.as_str())
                    .and_then(|(_, definition)| definition.split_once("\n$$;"))
            })
            .unwrap_or_else(|| panic!("platform.{function} must be in the installed schema"))
            .0;
        let literal = body
            .split_once("split_part(caller.operation, '@', 1) IS DISTINCT FROM '")
            .and_then(|(_, comparison)| comparison.split_once('\''))
            .unwrap_or_else(|| panic!("platform.{function} must compare an operation name"))
            .0;
        let (_, attachment) = HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == route)
            .unwrap_or_else(|| panic!("the route for platform.{function} must be registered"));
        let registered = attachment.operation.as_str();
        let name = registered.split_once('@').map_or(registered, |(name, _)| name);
        assert_eq!(literal, name, "platform.{function}");
    }
}

/// Install the project database and exercise its access rules.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn app_schema_applies_and_enforces_isolation_on_postgres() {
    const U1: &str = "11111111-1111-1111-1111-111111111111";
    const U2: &str = "22222222-2222-2222-2222-222222222222";
    const U3: &str = "33333333-3333-3333-3333-333333333333";

    let case_server = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = "fixture_1";
    let test_database = identity::project(&case_server, database).await;
    let url = test_database.as_str();

    let app_login = WorkloadRoleFamily::App.login_name();
    let migration_login = WorkloadRoleFamily::Migration.login_name();

    let mut script = format!("SET ROLE {migration_login};\n");
    // Seed one environment with known users, roles, and permissions.
    // The fixture writes as U1, its test principal, whose row stamps itself.
    let seed = transaction_identity_sql(
        &U1.parse().unwrap(),
        "",
        "fixture",
        Some("admin:seed-isolation-fixture"),
        None,
    );
    writeln!(
        script,
        "BEGIN; {seed};\n\
         INSERT INTO platform.\"user\" (id, issuer, sub, type, email) VALUES \
           ('{U1}','https://fixture.example','{U1}','user','u1@t1'),\n\
           ('{U2}','wamn','{U2}','service','u2@t1'),\n\
           ('{U3}','https://fixture.example','{U3}','user','u3@t2');\n\
         INSERT INTO platform.role (name) VALUES ('admin'),('clerk');\n\
         INSERT INTO platform.user_role (user_id, role_name) VALUES ('{U2}','admin');\n\
         INSERT INTO platform.permission (role_name, permission) VALUES ('clerk','platform-fixture:widget/get');"
    )
    .expect("writing to a String cannot fail");

    script.push_str("COMMIT;\n");
    // Each generation reads the users, roles, and permissions of its database.
    writeln!(
        script,
        "BEGIN;\n\
         SET LOCAL ROLE {app_login};\n\
         DO $$ BEGIN\n\
           ASSERT current_user='{app_login}', 'project authority is the prepared project-1 generation';\n\
           ASSERT (SELECT count(*) FROM platform.\"user\" WHERE id IN ('{U1}', '{U2}', '{U3}'))=3, 'the app sees the seeded accounts';\n\
           ASSERT (SELECT count(*) FROM platform.role)=2, 't1 sees its roles';\n\
           ASSERT (SELECT count(*) FROM platform.user_role)=1, 't1 sees its grant';\n\
           ASSERT (SELECT count(*) FROM platform.permission)=1, 't1 sees its permission';\n\
         END $$;\n\
         COMMIT;"
    )
    .expect("writing to a String cannot fail");
    // The ACL role reads the roles in its database.
    script.push_str(
        "BEGIN; SET LOCAL ROLE wamn_app; \
         DO $$ BEGIN ASSERT (SELECT count(*) FROM platform.role)=2, 'the ACL carrier reads the database roles'; END $$; \
         COMMIT;",
    );
    // users.id is an org-issued UUID: PostgreSQL must report both the exact type
    // and the absence of any server default.
    script.push_str(
        "DO $$ DECLARE t text; d text; BEGIN\n\
           SELECT pg_catalog.format_type(a.atttypid, a.atttypmod),\n\
                  pg_catalog.pg_get_expr(def.adbin, def.adrelid, true)\n\
             INTO t, d\n\
             FROM pg_catalog.pg_attribute AS a\n\
             JOIN pg_catalog.pg_class AS relation ON relation.oid = a.attrelid\n\
             JOIN pg_catalog.pg_namespace AS namespace ON namespace.oid = relation.relnamespace\n\
             LEFT JOIN pg_catalog.pg_attrdef AS def\n\
               ON def.adrelid = a.attrelid AND def.adnum = a.attnum\n\
            WHERE namespace.nspname='platform' AND relation.relname='user'\n\
              AND a.attname='id' AND a.attnum > 0 AND NOT a.attisdropped;\n\
           ASSERT t='uuid', 'user.id must be uuid (the app.user_id ownership target)';\n\
           ASSERT d IS NULL, 'users.id must have no server default; the org issues it';\n\
         END $$;\n",
    );
    script.push_str(
        "DO $$ BEGIN ASSERT NOT EXISTS (
        SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        WHERE n.nspname='platform' AND c.relkind IN ('r','p') AND (
            c.relrowsecurity OR c.relforcerowsecurity
            OR EXISTS (SELECT FROM pg_policy p WHERE p.polrelid=c.oid)
        )), 'application tables must use the database boundary'; END $$;\n",
    );
    // A disabled user row still identifies the actor in existing stamps.
    writeln!(
        script,
        "UPDATE platform.\"user\" SET active = false WHERE id = '{U1}';\n\
         DO $$ BEGIN\n\
           ASSERT EXISTS (SELECT FROM platform.\"user\" WHERE id = '{U1}' AND NOT active);\n\
         END $$;"
    )
    .expect("writing to a String cannot fail");
    // Each delete has exactly one dependent row, so each FK is tested independently.
    writeln!(
        script,
        "DO $$ BEGIN
           BEGIN
             DELETE FROM platform.role WHERE name = 'clerk';
             ASSERT false, 'a role with a permission cannot be deleted';
           EXCEPTION WHEN restrict_violation THEN NULL; END;
           BEGIN
             DELETE FROM platform.role WHERE name = 'admin';
             ASSERT false, 'an assigned role cannot be deleted';
           EXCEPTION WHEN restrict_violation THEN NULL; END;
           BEGIN
             DELETE FROM platform.\"user\" WHERE id = '{U2}';
             ASSERT false, 'a user with a role assignment cannot be deleted';
           EXCEPTION WHEN restrict_violation THEN NULL; END;
         END $$;"
    )
    .expect("writing to a String cannot fail");

    run(url, &script).await;

    let mut wrong_credential = test_database;
    wrong_credential.set_username(app_login).unwrap();
    wrong_credential
        .set_password(Some(WRONG_APP_PASSWORD))
        .unwrap();
    let error = wamn_postgres::connect(wrong_credential.as_str())
        .await
        .unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("28P01")
    );
}

async fn run(url: &str, script: &str) {
    let mut connection = wamn_postgres::connect(url).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(script))
        .execute(&mut connection)
        .await
        .unwrap();
}

/// Project history covers the platform and catalog, including credential metadata.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn project_history_covers_platform_and_catalog_writes() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = wamn_test_infrastructure::identity::project(&postgres, "platform_history").await;
    let platform_login = WorkloadRoleFamily::Platform.login_name();
    let executor = wamn_principal::PlatformComponent::Executor.principal_name();
    let pat_actor = "11111111-1111-1111-1111-111111111111".parse().unwrap();
    let bind = transaction_identity_sql(
        &pat_actor,
        "",
        "",
        Some("admin:project-history-fixture"),
        None,
    );
    let script = format!(
        r#"
DO $$
DECLARE
  source record;
  relation regclass;
  logs_rows boolean;
BEGIN
  FOR source IN
    SELECT schemaname, tablename FROM pg_tables
    WHERE schemaname IN ('platform', 'catalog')
      AND tablename::text !~ '_history$'
  LOOP
    relation := to_regclass(format('%I.%I', source.schemaname, source.tablename));
    logs_rows := source.schemaname = 'catalog' OR (source.tablename NOT IN (
      'credential_value', 'oauth_token', 'oauth_authorization', 'number_counter', 'write_log',
      'tx_identity', 'login_principal', 'connection_event', 'user_authority_version'
    ) AND NOT EXISTS (
      SELECT FROM pg_constraint c
      JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = ANY(c.conkey)
      WHERE c.conrelid = 'platform.connection_event'::regclass AND c.contype = 'f'
        AND c.confrelid = relation AND a.attname IN ('event_type', 'outcome')
    ));
    ASSERT logs_rows = EXISTS (
      SELECT FROM pg_trigger
      WHERE tgrelid = relation
        AND tgfoid = 'wamn_history.log_row_change()'::regprocedure
    ), format('%I.%I', source.schemaname, source.tablename);
  END LOOP;
END $$;

BEGIN;
SET LOCAL ROLE wamn_platform;
{bind};
INSERT INTO platform."user" (id, issuer, sub, type, email)
VALUES ('{pat_actor}', 'wamn', 'fixture', 'service', 'fixture@example.invalid');
INSERT INTO platform.pat (user_id, prefix, hash, label, expires_at)
VALUES ('{pat_actor}', '0123456789abcdef',
        'sha256:' || repeat('0', 64), 'fixture', now() + interval '1 day')
RETURNING id;
UPDATE platform.pat SET hash = 'sha256:' || repeat('1', 64) WHERE prefix = '0123456789abcdef';
WITH connection AS (
  INSERT INTO platform.connection
    (name, integration_type, auth_type, target_id, active_generation, service_principal_id)
  VALUES ('fixture', 'http', 'api_key', uuidv7(), 1, uuidv7())
  RETURNING id
), credential AS (
  INSERT INTO platform.credential (connection_id)
  SELECT id FROM connection
  RETURNING id, connection_id
)
INSERT INTO platform.connection_generation (connection_id, generation, credential_id)
SELECT connection_id, 1, id FROM credential;
RESET ROLE;
DELETE FROM platform.pat WHERE prefix = '0123456789abcdef';
COMMIT;

BEGIN;
SET LOCAL ROLE {platform_login};
INSERT INTO catalog.workflow
    (env, app, workflow_id, version, graph_json, graph_hash, trigger, path, execution_type, created_by)
VALUES ('dev', 'fixture', 'history-probe', 1, '{{}}', 'sha256:' || repeat('0', 64),
        'request', '/fixture', 'invoker', wamn_authority.platform_principal('{executor}'));
COMMIT;

DO $$ BEGIN
  ASSERT EXISTS (
    SELECT FROM platform.credential c
    JOIN platform.credential_history h ON h.row_key = jsonb_build_object('id', c.id)
    WHERE h.type = 'insert' AND h.changed_by = c.created_by
      AND h.operation = 'admin:project-history-fixture'
      AND h.after ->> 'connection_id' = c.connection_id::text
      AND NOT (h.after ? 'hint')
  );
END $$;
"#,
    );
    let mut connection = wamn_postgres::connect(database.as_str()).await.unwrap();
    let pat_id: uuid::Uuid = sqlx::raw_sql(sqlx::AssertSqlSafe(script))
        .fetch_all(&mut connection)
        .await
        .unwrap()
        .pop()
        .expect("PAT insert returns its ID")
        .get("id");
    let mut observer = wamn_test_infrastructure::database::observer(&postgres, "platform_history")
        .await
        .unwrap();
    let pat_history: Vec<(String, bool)> = sqlx::query_as(
        "SELECT type, changed_by = $1 AND operation = 'admin:project-history-fixture'
             AND NOT (before ? 'hash' OR after ? 'hash')
         FROM platform.pat_history
         WHERE row_key = jsonb_build_object('id', $2::uuid)
         ORDER BY position",
    )
    .bind(uuid::Uuid::from(pat_actor))
    .bind(pat_id)
    .fetch_all(&mut observer)
    .await
    .unwrap();
    assert!(
        pat_history
            .iter()
            .map(|(change, matches_expected_entry)| (change.as_str(), *matches_expected_entry))
            .eq([("insert", true), ("update", true), ("delete", true)]),
        "{pat_history:?}"
    );
    let (changed_by, operation): (uuid::Uuid, String) = sqlx::query_as(
        "SELECT changed_by, operation FROM catalog.workflow_history
         WHERE type = 'insert' AND row_key->>'workflow_id' = 'history-probe'",
    )
    .fetch_one(&mut observer)
    .await
    .unwrap();
    let executor_id =
        wamn_test_infrastructure::identity::platform_principal_id(&mut connection, &executor)
            .await
            .unwrap();
    assert_eq!(changed_by, uuid::Uuid::from(executor_id));
    assert_eq!(operation, "wamn:provisioning");
}

/// Row changes record the actor and operation, including key changes and revocations.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn platform_relations_log_every_row_change_on_postgres() {
    const U1: &str = "11111111-1111-1111-1111-111111111111";
    const U2: &str = "22222222-2222-2222-2222-222222222222";
    const U3: &str = "33333333-3333-3333-3333-333333333333";
    const SEED: &str = "admin:seed-history-fixture";
    const CHANGE: &str = "admin:change-history-fixture";
    const REMOVE: &str = "admin:remove-history-fixture";

    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let test_database = identity::project(&postgres, "history").await;
    let url = test_database.as_str();
    let migration_login = WorkloadRoleFamily::Migration.login_name();
    let mut script = format!("SET ROLE {migration_login};\n");
    let seed = transaction_identity_sql(&U1.parse().unwrap(), "", "fixture", Some(SEED), None);
    let change = transaction_identity_sql(&U2.parse().unwrap(), "", "fixture", Some(CHANGE), None);
    let remove = transaction_identity_sql(&U3.parse().unwrap(), "", "fixture", Some(REMOVE), None);
    writeln!(
        script,
        "BEGIN;\n\
         {seed};\n\
         INSERT INTO platform.\"user\" (id, issuer, sub, type, email) VALUES \
           ('{U1}','https://fixture.example','{U1}','user','u1@t1'),\n\
           ('{U2}','https://fixture.example','{U2}','user','u2@t2'),\n\
           ('{U3}','wamn','{U3}','service','u3@t1');\n\
         INSERT INTO platform.role (name) VALUES ('admin'), ('auditor');\n\
         INSERT INTO platform.user_role (user_id, role_name) VALUES \
           ('{U1}', 'admin'), ('{U3}', 'admin');\n\
         INSERT INTO platform.permission (role_name, permission) VALUES \
           ('auditor', 'platform-fixture:widget/get');\n\
         COMMIT;\n\
         BEGIN;\n\
         {change};\n\
         UPDATE platform.\"user\" SET active = false WHERE id = '{U2}';\n\
         UPDATE platform.role SET description = 'administrators' WHERE name = 'admin';\n\
         UPDATE platform.user_role SET role_name = 'auditor' WHERE user_id = '{U3}';\n\
         UPDATE platform.permission SET permission = 'platform-fixture:widget/list';\n\
         COMMIT;\n\
         BEGIN;\n\
         {remove};\n\
         UPDATE platform.\"user\" SET active = false WHERE id = '{U1}';\n\
         UPDATE platform.role SET active = false WHERE name = 'auditor';\n\
         DELETE FROM platform.user_role WHERE user_id = '{U1}' OR role_name = 'auditor';\n\
         DELETE FROM platform.permission WHERE role_name = 'auditor';\n\
         COMMIT;"
    )
    .expect("writing to a String cannot fail");
    // Each fixture mutation writes one entry. A key change writes a delete
    // and an insert instead of an update.
    for (table, inserted, updated, removed) in [
        ("user", 3, 1, 0),
        ("role", 2, 1, 0),
        ("user_role", 2, 0, 2),
        ("permission", 1, 0, 1),
    ] {
        let key_change = updated == 0;
        let deactivated = u32::from(matches!(table, "user" | "role"));
        let changed = if key_change { 2 } else { updated + deactivated };
        writeln!(script, "DO $$ BEGIN
            ASSERT (SELECT count(*) FROM platform.{table}_history) = {inserted} + {changed} + {removed};
            ASSERT (SELECT count(*) FROM platform.{table}_history WHERE type = 'insert'
                AND operation = '{SEED}' AND changed_by = '{U1}') = {inserted};
            ASSERT (SELECT count(*) FROM platform.{table}_history WHERE type = 'update'
                AND operation = '{CHANGE}' AND changed_by = '{U2}') = {updated};
            ASSERT (SELECT count(*) FROM platform.{table}_history WHERE type = 'delete'
                AND operation = '{REMOVE}' AND changed_by = '{U3}') = {removed};
            END $$;").unwrap();
        if key_change {
            for entry_type in ["delete", "insert"] {
                writeln!(
                    script,
                    "DO $$ BEGIN ASSERT (SELECT count(*) FROM platform.{table}_history
                    WHERE type = '{entry_type}' AND operation = '{CHANGE}'
                        AND changed_by = '{U2}') = 1; END $$;"
                )
                .unwrap();
            }
        }
    }
    writeln!(script, "DO $$ BEGIN
        ASSERT EXISTS (SELECT FROM platform.user_history WHERE type = 'update'
            AND row_key ->> 'id' = '{U2}' AND before -> 'active' = 'true'::jsonb AND after -> 'active' = 'false'::jsonb);
        ASSERT EXISTS (SELECT FROM platform.user_history WHERE type = 'update'
            AND operation = '{REMOVE}' AND changed_by = '{U3}'
            AND row_key ->> 'id' = '{U1}' AND before -> 'active' = 'true'::jsonb AND after -> 'active' = 'false'::jsonb);
        ASSERT EXISTS (SELECT FROM platform.role_history WHERE type = 'update'
            AND row_key ->> 'name' = 'admin' AND after ->> 'description' = 'administrators');
        ASSERT EXISTS (SELECT FROM platform.role_history WHERE type = 'update'
            AND operation = '{REMOVE}' AND changed_by = '{U3}'
            AND row_key ->> 'name' = 'auditor' AND before -> 'active' = 'true'::jsonb AND after -> 'active' = 'false'::jsonb);
        ASSERT EXISTS (SELECT FROM platform.user_role_history WHERE type = 'delete'
            AND operation = '{CHANGE}' AND row_key ->> 'user_id' = '{U3}' AND row_key ->> 'role_name' = 'admin');
        ASSERT EXISTS (SELECT FROM platform.user_role_history WHERE type = 'insert'
            AND operation = '{CHANGE}' AND row_key ->> 'user_id' = '{U3}' AND row_key ->> 'role_name' = 'auditor');
        ASSERT EXISTS (SELECT FROM platform.permission_history WHERE type = 'delete'
            AND operation = '{CHANGE}' AND row_key ->> 'permission' = 'platform-fixture:widget/get');
        ASSERT EXISTS (SELECT FROM platform.permission_history WHERE type = 'insert'
            AND operation = '{CHANGE}' AND row_key ->> 'permission' = 'platform-fixture:widget/list');
        ASSERT EXISTS (SELECT FROM platform.user_role_history WHERE type = 'delete'
            AND operation = '{REMOVE}' AND row_key ->> 'user_id' = '{U1}');
        ASSERT EXISTS (SELECT FROM platform.user_role_history WHERE type = 'delete'
            AND operation = '{REMOVE}' AND row_key ->> 'user_id' = '{U3}' AND row_key ->> 'role_name' = 'auditor');
        ASSERT EXISTS (SELECT FROM platform.permission_history WHERE type = 'delete'
            AND operation = '{REMOVE}' AND row_key ->> 'permission' = 'platform-fixture:widget/list');
        ASSERT NOT EXISTS (SELECT FROM platform.user_role);
        ASSERT NOT EXISTS (SELECT FROM platform.permission);
        END $$;").unwrap();
    run(url, &script).await;
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn timestamptz_image_spells_timestamptz_as_the_platform_canonicalizer_on_postgres() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let url = postgres
        .create_database("history")
        .await
        .unwrap()
        .to_string();

    let timestamps = [
        "2026-10-01T09:07:00+02:00",
        "2026-10-01T09:07:00.25Z",
        "2026-10-01T09:07:00.123456-03:30",
        "1969-12-31T23:59:59.999999Z",
        "infinity",
    ];
    let mut connection = wamn_postgres::connect(&url).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(record_history_sql()))
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::raw_sql(
        "SET TimeZone = 'America/St_Johns';
         CREATE TEMPORARY TABLE spelled (id integer PRIMARY KEY, at timestamptz NOT NULL);",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO spelled
         SELECT ordinal, input::timestamptz
         FROM unnest($1::text[]) WITH ORDINALITY AS inputs(input, ordinal)",
    )
    .bind(timestamps.as_slice())
    .execute(&mut connection)
    .await
    .unwrap();
    let rows = sqlx::raw_sql(
        "SELECT CASE WHEN isfinite(at) THEN (extract(epoch FROM at) * 1000000)::bigint END,
                wamn_history.timestamptz_image(at) #>> '{}',
                wamn_history.timestamptz_image(at) = wamn_history.row_image(spelled) -> 'at'
         FROM spelled ORDER BY id",
    )
    .fetch_all(&mut connection)
    .await
    .unwrap();
    assert_eq!(rows.len(), timestamps.len());
    for row in rows {
        let micros: Option<i64> = row.get(0);
        let spelling: &str = row.get(1);
        assert!(row.get::<bool, _>(2), "row image differs for {spelling}");
        if let Some(micros) = micros {
            let held =
                chrono::DateTime::from_timestamp_micros(micros).expect("the value is in range");
            assert_eq!(spelling, wamn_scalar::format_timestamptz(held));
        }
    }
}

const HISTORY_PROBE: &str = r#"
CREATE TABLE public.history_probe (
    id integer PRIMARY KEY,
    amount numeric NOT NULL,
    created_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT
);
SELECT wamn_history.create_history_table('public', 'history_probe');
CREATE TRIGGER history_stamp BEFORE INSERT OR UPDATE ON public.history_probe
    FOR EACH ROW EXECUTE FUNCTION wamn_history.stamp_row(
        'created_at', 'created_by', 'updated_at', 'updated_by');
CREATE TRIGGER history_log AFTER INSERT OR UPDATE OR DELETE ON public.history_probe
    FOR EACH ROW EXECUTE FUNCTION wamn_history.log_row_change('unlimited');
"#;

const HISTORY_ACTOR: &str = "00000000-0000-4000-8000-00000000000a";
const OTHER_HISTORY_ACTOR: &str = "00000000-0000-4000-8000-00000000000b";

async fn install_history_probe(postgres: &Postgres, name: &str) -> (url::Url, sqlx::PgConnection) {
    let admin_url = identity::project(postgres, name).await;
    let owner_url = postgres
        .database_url(
            name,
            WorkloadRoleFamily::Migration.login_name(),
            database::PASSWORD,
        )
        .unwrap();
    let mut owner = wamn_postgres::connect(owner_url.as_str()).await.unwrap();
    let script = format!(
        r#"
BEGIN;
{}
INSERT INTO platform."user" (id, issuer, sub, type, email) VALUES
    ('{HISTORY_ACTOR}', 'https://fixture.invalid', 'history', 'user', 'history@fixture.invalid'),
    ('{OTHER_HISTORY_ACTOR}', 'https://fixture.invalid', 'other-history', 'user', 'other-history@fixture.invalid');
COMMIT;
"#,
        wamn_postgres::bind_platform_principal_sql(wamn_principal::PlatformComponent::Provisioning),
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(script))
        .execute(&mut owner)
        .await
        .unwrap();
    sqlx::raw_sql(HISTORY_PROBE)
        .execute(&mut owner)
        .await
        .unwrap();
    (admin_url, owner)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn app_history_keeps_bound_actor_and_records_scale_changes() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let (database, _) = install_history_probe(&postgres, "application_history").await;
    let url = database.as_str();

    let actor = HISTORY_ACTOR.parse().unwrap();
    let other = OTHER_HISTORY_ACTOR.parse().unwrap();
    let create = transaction_identity_sql(
        &actor,
        "",
        "fixture",
        Some("fixture:probe/create@1.0.0"),
        None,
    );
    let update = transaction_identity_sql(
        &other,
        "",
        "fixture",
        Some("fixture:probe/update@1.0.0"),
        None,
    );
    let update_as_creator = transaction_identity_sql(
        &actor,
        "",
        "fixture",
        Some("fixture:probe/update@1.0.0"),
        None,
    );
    let delete = transaction_identity_sql(
        &actor,
        "",
        "fixture",
        Some("fixture:probe/delete@1.0.0"),
        None,
    );

    run(
        url,
        &format!(
            r"
GRANT SELECT, INSERT, UPDATE, DELETE ON public.history_probe TO wamn_app;

BEGIN;
SET LOCAL ROLE wamn_app;
{create};
SELECT set_config('app.user_id', '{OTHER_HISTORY_ACTOR}', true);
INSERT INTO public.history_probe (id, amount, created_by, updated_by, created_at, updated_at)
VALUES (1, 1.0, '{OTHER_HISTORY_ACTOR}', '{OTHER_HISTORY_ACTOR}', '2000-01-01', '2000-01-01');
INSERT INTO public.history_probe (id, amount) VALUES (2, 2.0);
DO $$ BEGIN
    ASSERT (SELECT count(*) FROM public.history_probe WHERE created_by = '{HISTORY_ACTOR}'
            AND updated_by = '{HISTORY_ACTOR}' AND created_at = transaction_timestamp()
            AND updated_at = transaction_timestamp()) = 2;
END $$;
COMMIT;
"
        ),
    )
    .await;

    // A separate query gives the update a later transaction timestamp.
    run(
        url,
        &format!(
            r#"
BEGIN;
SET LOCAL ROLE wamn_app;
{update};
INSERT INTO public.history_probe (id, amount) VALUES (1, 1.00)
ON CONFLICT (id) DO UPDATE
SET amount = EXCLUDED.amount, created_at = EXCLUDED.created_at, created_by = EXCLUDED.created_by;
DO $$ BEGIN
    ASSERT EXISTS (SELECT FROM public.history_probe WHERE id = 1 AND created_by = '{HISTORY_ACTOR}'
                   AND created_at < transaction_timestamp() AND updated_by = '{OTHER_HISTORY_ACTOR}'
                   AND updated_at = transaction_timestamp());
    ASSERT EXISTS (SELECT FROM public.history_probe WHERE id = 2 AND updated_by = '{HISTORY_ACTOR}');
END $$;
COMMIT;

BEGIN;
SET LOCAL ROLE wamn_app;
{update_as_creator};
UPDATE public.history_probe SET amount = amount, updated_at = '2000-01-01',
    updated_by = '{HISTORY_ACTOR}' WHERE id = 1;
COMMIT;

DO $$ BEGIN
    ASSERT EXISTS (SELECT FROM public.history_probe_history AS h JOIN public.history_probe AS p ON p.id = 1
                   WHERE h.row_key = '{{"id":1}}' AND h.type = 'insert'
                     AND h.changed_by = '{HISTORY_ACTOR}' AND h.changed_at = p.created_at
                     AND h.before = '{{}}' AND (h.after ->> 'amount') = '1.0');
    ASSERT EXISTS (SELECT FROM public.history_probe_history AS h JOIN public.history_probe AS p ON p.id = 1
                   WHERE h.row_key = '{{"id":1}}' AND h.type = 'update'
                     AND h.changed_by = '{OTHER_HISTORY_ACTOR}' AND h.changed_at = p.updated_at
                     AND p.updated_by = h.changed_by AND (h.before ->> 'amount') = '1.0'
                     AND (h.after ->> 'amount') = '1.00');
    ASSERT (SELECT count(*) FROM public.history_probe_history WHERE row_key = '{{"id":1}}') = 2;
END $$;

BEGIN;
SET LOCAL ROLE wamn_app;
{delete};
DELETE FROM public.history_probe WHERE id = 1;
RESET ROLE;
DO $$ BEGIN
    ASSERT EXISTS (SELECT FROM public.history_probe_history
                   WHERE row_key = '{{"id":1}}' AND type = 'delete'
                     AND changed_by = '{HISTORY_ACTOR}' AND changed_at = transaction_timestamp()
                     AND transaction_id = pg_current_xact_id()::text::bigint
                     AND operation = 'fixture:probe/delete@1.0.0' AND after = '{{}}'
                     AND before ->> 'amount' = '1.00' AND before ->> 'id' = '1'
                     AND before ->> 'created_by' = '{HISTORY_ACTOR}');
END $$;
COMMIT;
"#
        ),
    )
    .await;
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn history_refuses_unattributed_or_invalid_writes_atomically() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let (database, mut owner) = install_history_probe(&postgres, "history_refusal").await;
    let url = database.as_str();

    let actor = HISTORY_ACTOR.parse().unwrap();
    sqlx::raw_sql(
        r"
CREATE TABLE public.keyless_history_probe (id integer);
SELECT wamn_history.create_history_table('public', 'keyless_history_probe');
CREATE TRIGGER history_log AFTER INSERT ON public.keyless_history_probe
    FOR EACH ROW EXECUTE FUNCTION wamn_history.log_row_change('unlimited');
GRANT SELECT, INSERT, UPDATE, DELETE ON public.history_probe TO wamn_app;
",
    )
    .execute(&mut owner)
    .await
    .unwrap();

    let mut seed = transaction(&mut owner, &actor, "admin:seed-history-probe")
        .await
        .unwrap();
    sqlx::raw_sql(
        r"
INSERT INTO public.history_probe (id, amount) VALUES (1, 1);

DO $$ BEGIN
    BEGIN
        INSERT INTO public.keyless_history_probe VALUES (1);
        ASSERT false, 'logged write without a primary key';
    EXCEPTION WHEN SQLSTATE '55000' THEN NULL;
    END;
END $$;
",
    )
    .execute(&mut *seed)
    .await
    .unwrap();
    seed.commit().await.unwrap();

    let without_operation = transaction_identity_sql(&actor, "", "fixture", None, None);
    let mut script = format!(
        r"
BEGIN;
SET LOCAL ROLE wamn_app;
DO $$ BEGIN
    BEGIN
        INSERT INTO public.history_probe (id, amount) VALUES (2, 2);
        ASSERT false, 'insert without an actor';
    EXCEPTION WHEN SQLSTATE '55000' THEN NULL;
    END;
    BEGIN
        UPDATE public.history_probe SET amount = amount WHERE id = 1;
        ASSERT false, 'no-op without an actor';
    EXCEPTION WHEN SQLSTATE '55000' THEN NULL;
    END;
END $$;
{without_operation};
DO $$ BEGIN
    BEGIN
        DELETE FROM public.history_probe WHERE id = 1;
        ASSERT false, 'delete without an operation';
    EXCEPTION WHEN SQLSTATE '55000' THEN NULL;
    END;
END $$;
COMMIT;
"
    );
    for proposed in [
        "fixture:probe/update",
        "fixture:probe/update@",
        "Fixture:probe/update@1",
        "fixture_probe:probe/update@1",
        "fixture--probe:probe/update@1",
        "fixture-:probe/update@1",
        "1fixture:probe/update@1",
        "fixture:probe/update@1/extra",
        "fixture:probe/update@1@2",
        "fixture:probe/update@ 1",
        "fixture:probe/update@1\u{a0}",
        "wamn:",
        "wamn:Audit-retention",
        "wamn:audit_retention",
        "wamn:audit-retention/run",
        "admin:",
        "admin:fix--grades",
        "admin:fix-grades ",
        " admin:fix-grades",
        "operator:fix-grades",
    ] {
        let bind = transaction_identity_sql(&actor, "", "fixture", Some(proposed), None);
        writeln!(
            script,
            "DO $$ BEGIN
                BEGIN
                    {bind};
                    UPDATE public.history_probe SET amount = 2 WHERE id = 1;
                    ASSERT false, 'invalid operation %', {};
                EXCEPTION WHEN check_violation THEN NULL;
                END;
            END $$;",
            postgres_protocol::escape::escape_literal(proposed)
        )
        .unwrap();
    }
    script.push_str(
        r"
DO $$ BEGIN
    ASSERT EXISTS (SELECT FROM public.history_probe WHERE id = 1 AND amount = 1);
    ASSERT (SELECT count(*) FROM public.history_probe) = 1;
    ASSERT (SELECT count(*) FROM public.history_probe_history) = 1;
    ASSERT NOT EXISTS (SELECT FROM public.keyless_history_probe);
    ASSERT NOT EXISTS (SELECT FROM public.keyless_history_probe_history);
END $$;
",
    );
    run(url, &script).await;
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn history_tables_keep_the_entry_shape_and_reject_truncated_names() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let (_, mut owner) = install_history_probe(&postgres, "history_shape").await;

    sqlx::raw_sql(
        r"
SELECT wamn_history.create_history_table('public', 'history_probe');
SELECT wamn_history.create_history_table('public', repeat('r', 31));

DO $$ BEGIN
    ASSERT EXISTS (
        SELECT FROM pg_index AS i
        WHERE i.indrelid = 'public.history_probe_history'::regclass AND i.indisprimary
          AND ARRAY(SELECT a.attname FROM unnest(i.indkey) WITH ORDINALITY AS key(attnum, ord)
                    JOIN pg_attribute AS a ON a.attrelid = i.indrelid AND a.attnum = key.attnum
                    ORDER BY key.ord) = ARRAY['row_key', 'position']::name[]);
    ASSERT EXISTS (
        SELECT FROM pg_attribute
        WHERE attrelid = 'public.history_probe_history'::regclass AND attname = 'position'
          AND atttypid = 'bigint'::regtype AND attidentity = 'a');
    ASSERT NOT EXISTS (
        SELECT FROM (VALUES
            ('position', 'bigint'::regtype), ('id', 'uuid'::regtype),
            ('row_key', 'jsonb'::regtype), ('type', 'text'::regtype), ('operation', 'text'::regtype),
            ('changed_by', 'uuid'::regtype), ('changed_at', 'timestamptz'::regtype),
            ('transaction_id', 'bigint'::regtype), ('before', 'jsonb'::regtype), ('after', 'jsonb'::regtype)
        ) AS entry(column_name, column_type)
        WHERE NOT EXISTS (
            SELECT FROM pg_attribute
            WHERE attrelid = 'public.history_probe_history'::regclass AND attnum > 0
              AND attname = entry.column_name AND atttypid = entry.column_type AND attnotnull));
    ASSERT NOT EXISTS (
        SELECT FROM pg_class
        WHERE oid IN ('public.history_probe_history'::regclass,
                      pg_get_serial_sequence('public.history_probe_history', 'position')::regclass)
          AND relowner <> (SELECT datdba FROM pg_database WHERE datname = current_database()));
    ASSERT EXISTS (
        SELECT FROM pg_constraint
        WHERE conrelid = ('public.' || repeat('r', 31) || '_history')::regclass
          AND conname = repeat('r', 31) || '_history_transaction_id_not_null');
    BEGIN
        PERFORM wamn_history.create_history_table('public', repeat('r', 32));
        ASSERT false, 'overlong derived identifier';
    EXCEPTION WHEN invalid_parameter_value THEN NULL;
    END;
    BEGIN
        PERFORM wamn_history.create_history_table('public', repeat('é', 16));
        ASSERT false, 'overlong multibyte derived identifier';
    EXCEPTION WHEN invalid_parameter_value THEN NULL;
    END;
    BEGIN
        INSERT INTO public.history_probe_history
            (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
        VALUES ('{}', 'upsert', 'admin:probe', uuidv7(), now(), 1, '{}', '{}');
        ASSERT false, 'invalid history entry type';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
END $$;
",
    )
    .execute(&mut owner)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn run_queue_stamps_scheduled_runs() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = identity::project(&postgres, "run_queue_history").await;
    let script = format!(
        r"
BEGIN;
{}
INSERT INTO wamn_run.run
    (run_id, graph_id, graph_version, graph_hash, package_id, env,
     trigger_source, execution_principal_id, execution_role, invoked_by)
VALUES ('run', 'fixture', 1, 'sha256:' || repeat('d', 64), 'package', 'dev',
        'schedule', wamn_authority.platform_principal('{workflow}'), 'admin', 'schedule');
INSERT INTO wamn_run.run_queue (run_id) VALUES ('run');
DO $$ BEGIN
    ASSERT EXISTS (SELECT FROM wamn_run.run_queue WHERE run_id = 'run'
                   AND created_by = wamn_authority.platform_principal('{provisioning}')
                   AND updated_by = created_by
                   AND created_at = transaction_timestamp() AND updated_at = created_at);
END $$;
COMMIT;
",
        wamn_postgres::bind_platform_principal_sql(wamn_principal::PlatformComponent::Provisioning),
        provisioning = wamn_principal::PlatformComponent::Provisioning.principal_name(),
        workflow = wamn_identity_protocol::WORKFLOW_USER_NAME,
    );
    run(database.as_str(), &script).await;
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn concurrent_history_uses_the_last_committed_row_image() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let name = "concurrent_history";
    let (database, mut owner) = install_history_probe(&postgres, name).await;
    let url = database.as_str();
    // The owner writes as provisioning so both updates change updated_by.
    sqlx::query(
        "INSERT INTO public.history_probe (id, amount) VALUES (1, 1), (2, 1), (3, 1), (4, 1);",
    )
    .execute(&mut owner)
    .await
    .unwrap();

    let mut first = wamn_postgres::connect(url).await.unwrap();
    let mut second = wamn_postgres::connect(url).await.unwrap();
    let mut observer = database::observer(&postgres, name).await.unwrap();
    let second_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut second)
        .await
        .unwrap();
    let first_actor = HISTORY_ACTOR.parse().unwrap();
    let second_actor = OTHER_HISTORY_ACTOR.parse().unwrap();
    let advance = "UPDATE public.history_probe SET amount = amount + 1 WHERE id = $1";

    for (id, commit_first) in [(1, true), (2, false)] {
        let mut earlier = transaction(&mut first, &first_actor, "admin:advance-history")
            .await
            .unwrap();
        sqlx::query(advance)
            .bind(id)
            .execute(&mut *earlier)
            .await
            .unwrap();
        let mut later = transaction(&mut second, &second_actor, "admin:advance-history")
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let release = async {
                loop {
                    let blocked: bool =
                        sqlx::query_scalar("SELECT cardinality(pg_blocking_pids($1)) > 0")
                            .bind(second_pid)
                            .fetch_one(&mut observer)
                            .await
                            .unwrap();
                    if blocked {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                if commit_first {
                    earlier.commit().await.unwrap();
                } else {
                    earlier.rollback().await.unwrap();
                }
            };
            let update = async {
                sqlx::query(advance)
                    .bind(id)
                    .execute(&mut *later)
                    .await
                    .unwrap();
                later.commit().await.unwrap();
            };
            tokio::join!(release, update);
        })
        .await
        .expect("competing writers finish");
    }

    let mut earlier = transaction(&mut first, &first_actor, "admin:advance-history")
        .await
        .unwrap();
    let mut later = transaction(&mut second, &second_actor, "admin:advance-history")
        .await
        .unwrap();
    sqlx::query(advance)
        .bind(3_i32)
        .execute(&mut *earlier)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        sqlx::query(advance)
            .bind(4_i32)
            .execute(&mut *later)
            .await
            .unwrap();
        later.commit().await.unwrap();
    })
    .await
    .expect("writers on independent rows can commit out of order");
    earlier.commit().await.unwrap();

    let script = format!(
        r#"
DO $$ BEGIN
    ASSERT EXISTS (
        SELECT FROM public.history_probe_history AS first
        JOIN public.history_probe_history AS second USING (row_key)
        WHERE first.row_key = '{{"id":1}}' AND first.type = 'update' AND second.type = 'update'
          AND first.changed_by = '{HISTORY_ACTOR}' AND second.changed_by = '{OTHER_HISTORY_ACTOR}'
          AND first.position < second.position AND first.transaction_id <> second.transaction_id
          AND first.before -> 'amount' = '1' AND first.after = second.before
          AND second.after -> 'amount' = '3');
    ASSERT (SELECT count(*) FROM public.history_probe_history WHERE row_key = '{{"id":2}}') = 2;
    ASSERT EXISTS (SELECT FROM public.history_probe_history
                   WHERE row_key = '{{"id":2}}' AND type = 'update'
                     AND changed_by = '{OTHER_HISTORY_ACTOR}' AND before -> 'amount' = '1'
                     AND after -> 'amount' = '2');
    ASSERT EXISTS (
        SELECT FROM public.history_probe_history AS first, public.history_probe_history AS second
        WHERE first.row_key = '{{"id":3}}' AND second.row_key = '{{"id":4}}'
          AND first.type = 'update' AND second.type = 'update'
          AND first.position < second.position
          AND first.after -> 'amount' = '2' AND second.after -> 'amount' = '2');
END $$;
"#
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(script))
        .execute(&mut observer)
        .await
        .unwrap();
}
