//! The App login can read platform authorization and configuration rows.
//! It cannot write those rows or access platform history.
//!
//! Each test uses its own PostgreSQL server. The project chart supplies the
//! migration login for setup and the App login for the authorization tests.

use std::fmt::Write as _;

use sqlx::Connection as _;

use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::caller_settings_sql;
use wamn_test_infrastructure::identity;

/// The user the seeded rows belong to.
const U1: &str = "11111111-1111-1111-1111-111111111111";
/// An unused user id for the refused inserts.
const U2: &str = "22222222-2222-2222-2222-222222222222";
/// A number sequence of [`APP`].
const SEQUENCE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
/// The application that owns [`SEQUENCE`].
const APP: &str = "receiving";

async fn seed_authority_fixture(connection: &mut sqlx::PgConnection) -> anyhow::Result<()> {
    let migration_login = WorkloadRoleFamily::Migration.login_name();
    let user = U1.parse()?;
    let mut transaction = connection.begin().await?;
    wamn_test_infrastructure::database::execute(
        &mut transaction,
        &format!("SET LOCAL ROLE {migration_login}"),
    )
    .await?;
    wamn_postgres::bind_transaction_identity(
        &mut transaction,
        &user,
        "",
        "fixture",
        Some("admin:seed-authority-fixture"),
        None,
    )
    .await?;
    let user = uuid::Uuid::from(user);
    sqlx::query(
        r#"INSERT INTO platform."user" (id, issuer, sub, type, email)
           VALUES ($1, 'https://fixture.example', $1::uuid::text, 'user', 'u1@t1')"#,
    )
    .bind(user)
    .execute(&mut *transaction)
    .await?;
    sqlx::raw_sql(
        "INSERT INTO platform.role (name) VALUES ('admin'), ('auditor');
         INSERT INTO platform.permission (role_name, permission)
         VALUES ('auditor', 'platform-fixture:widget/get');",
    )
    .execute(&mut *transaction)
    .await?;
    sqlx::query("INSERT INTO platform.user_role (user_id, role_name) VALUES ($1, 'admin')")
        .bind(user)
        .execute(&mut *transaction)
        .await?;
    let pattern = "P-{seq:po,width=8}";
    let parts = wamn_number_pattern::postgres_parts(&wamn_number_pattern::parse(pattern)?);
    sqlx::query(
        "INSERT INTO platform.number_sequence (id, app, name, pattern, pattern_parts)
         VALUES ($1, $2, 'purchase_order', $3, $4)",
    )
    .bind(SEQUENCE.parse::<uuid::Uuid>()?)
    .bind(APP)
    .bind(pattern)
    .bind(parts)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// The relations the trust chain resolves `app.user_id` / `app.role` from, the
/// environment status, and the platform configuration tables are readable
/// through `wamn_app` and writable by nobody through it: author SQL that could
/// insert its own `user_role` row could change the input to its own
/// generated policies, and author SQL that could
/// write counter state could reissue numbers.
///
/// One insert reuses the provisioning principal ID that the schema seeds.
/// The test checks that PostgreSQL refuses all of these writes with `42501`.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn author_sql_cannot_write_the_relations_that_authorize_it() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let url = identity::project(&postgres, "project_authority").await;

    let mut connection = wamn_postgres::connect(url.as_str()).await.unwrap();
    seed_authority_fixture(&mut connection).await.unwrap();
    let app_generation = WorkloadRoleFamily::App.login_name();
    let migration_login = WorkloadRoleFamily::Migration.login_name();
    let mut script = format!("SET ROLE {migration_login};\n");
    let bind = caller_settings_sql(
        &U1.parse().unwrap(),
        "",
        "fixture",
        Some("admin:authority-fixture"),
        None,
    );
    writeln!(
        script,
        r#"
DO $$
DECLARE relation text; operation text;
BEGIN
  FOREACH relation IN ARRAY ARRAY['user','role','user_role','permission','env',
                                  'external_system','connection','number_sequence','number_counter'] LOOP
    ASSERT has_table_privilege('wamn_app'::name, ('platform.'||relation)::text, 'SELECT'::text),
      format('%s must stay readable — the platform revokes writes, not reads', relation);
    FOREACH operation IN ARRAY ARRAY['INSERT','UPDATE','DELETE','TRUNCATE'] LOOP
      ASSERT NOT has_table_privilege('wamn_app'::name, ('platform.'||relation)::text, operation),
        format('wamn_app holds %s on %s — author SQL can change its own authorization', operation, relation);
    END LOOP;
  END LOOP;
END $$;

BEGIN;
SELECT {bind};
UPDATE platform."user" SET active = false WHERE id = '{U1}';
SET LOCAL ROLE {app_generation};

DO $$ BEGIN
  ASSERT current_user = '{app_generation}',
    'the project authority is the prepared App generation';
  ASSERT EXISTS (SELECT FROM platform."user" WHERE id = '{U1}' AND NOT active),
    'disabled users are still readable';
  ASSERT (SELECT count(*) FROM platform.user_role) = 1,
    'the role linkage 4.2 resolves app.role from is still readable';
END $$;

DO $$
DECLARE probe_sql text;
BEGIN
  FOREACH probe_sql IN ARRAY ARRAY[
    'INSERT INTO platform."user" (id, issuer, sub, type, email) VALUES (''{U2}'', ''https://fixture.example'', ''{U2}'', ''user'', ''intruder@t1'')',
    'INSERT INTO platform."user" (id, issuer, sub, type, email, display_name) SELECT id, ''wamn:platform'', id::text, ''platform'', ''provisioning@example.invalid'', ''wamn:provisioning'' FROM wamn_authority.platform_principal(''wamn:provisioning'') AS provisioning(id)',
    'UPDATE platform."user" SET active = true',
    'UPDATE platform."user" SET display_name = ''wamn:intruder''',
    'DELETE FROM platform."user"',
    'INSERT INTO platform.role (name) VALUES (''superadmin'')',
    'UPDATE platform.role SET description = ''changed''',
    'DELETE FROM platform.role',
    'INSERT INTO platform.user_role (user_id, role_name) VALUES (''{U1}'', ''auditor'')',
    'UPDATE platform.user_role SET role_name = ''admin''',
    'DELETE FROM platform.user_role',
    'INSERT INTO platform.permission (role_name, permission) VALUES (''auditor'', ''platform-fixture:widget/list'')',
    'UPDATE platform.permission SET permission = ''platform-fixture:widget/list''',
    'DELETE FROM platform.permission',
    'INSERT INTO platform.number_counter_state (sequence_id, counter, key_value, value) VALUES (''{SEQUENCE}'', ''po'', '''', 100)',
    'UPDATE platform.number_counter_state SET value = 1',
    'DELETE FROM platform.number_counter_state',
    'INSERT INTO platform.number_sequence (app, name, pattern) VALUES (''receiving'', ''forged'', ''F-{{seq:f}}'')',
    'UPDATE platform.number_sequence SET pattern = ''F-{{seq:f}}''',
    'INSERT INTO platform.external_system (id,name) VALUES (uuidv7(),''forged'')',
    'DELETE FROM platform.connection',
    'INSERT INTO platform.env (active) VALUES (true)',
    'UPDATE platform.env SET active = true',
    'DELETE FROM platform.env'
  ] LOOP
    BEGIN
      EXECUTE probe_sql;
      RAISE EXCEPTION 'author SQL mutated a platform-protected relation: %', probe_sql;
    EXCEPTION WHEN insufficient_privilege THEN NULL;
    END;
  END LOOP;
END $$;

ROLLBACK;"#
    )
    .expect("writing to a String cannot fail");
    wamn_test_infrastructure::database::execute(&mut connection, &script)
        .await
        .unwrap();
}

/// App history stays readable and records the actor of a base table write.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn author_sql_reads_app_history_and_cannot_write_it_directly() -> anyhow::Result<()> {
    use std::path::Path;

    use wamn_test_infrastructure::database;

    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let database_name = "project_history";
    let url = identity::project(&postgres, database_name).await;

    let bind = caller_settings_sql(
        &U1.parse().unwrap(),
        "",
        "fixture",
        Some("admin:authority-fixture"),
        None,
    );
    let mut connection = wamn_postgres::connect(url.as_str()).await?;
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/fixtures/platform_fixture");
    let migration_login: wamn_role::LoginName =
        WorkloadRoleFamily::Migration.login_name().parse()?;
    database::execute(
        &mut connection,
        &format!("SET ROLE {migration_login}; CREATE SCHEMA inventory"),
    )
    .await?;
    crate::project_migration::grant_model_schema_access(
        &mut connection,
        &migration_login,
        "inventory",
    )
    .await?;
    wamn_postgres::package_migrations::migrator(&fixture)
        .await?
        .run_direct(None, &mut connection, false)
        .await?;
    let app_login = WorkloadRoleFamily::App.login_name();
    database::execute(
        &mut connection,
        &format!(
            r"
DO $$
BEGIN
  ASSERT NOT EXISTS (
    SELECT FROM pg_trigger t
    JOIN pg_proc p ON p.oid = t.tgfoid
    JOIN pg_class c ON c.oid = t.tgrelid
    JOIN pg_class h ON h.relnamespace = c.relnamespace AND h.relname = c.relname || '_history'
    WHERE c.relnamespace = 'inventory'::regnamespace
      AND t.tgname = 'wamn_record_history_log'
      AND (NOT p.prosecdef OR p.proowner <> h.relowner OR EXISTS (
        SELECT FROM aclexplode(COALESCE(p.proacl, acldefault('f', p.proowner)))
        WHERE grantee = 0 AND privilege_type = 'EXECUTE'
      ))
  ), 'generated history functions must run as the history table owner';
END $$;

BEGIN;
SET LOCAL ROLE {app_login};
SELECT {bind};
DO $$
DECLARE history text;
BEGIN
  FOR history IN
    SELECT format('%I.%I', n.nspname, c.relname)
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'inventory' AND c.relkind IN ('r', 'p') AND c.relname::text ~ '_history$'
  LOOP
    ASSERT has_table_privilege(history, 'SELECT'), history;
    ASSERT NOT has_table_privilege(history, 'DELETE'), history;
    ASSERT NOT has_any_column_privilege(history, 'INSERT,UPDATE'), history;
    ASSERT NOT has_sequence_privilege(pg_get_serial_sequence(history, 'position'),
                                      'USAGE,SELECT,UPDATE'), history;
    BEGIN
      EXECUTE format('INSERT INTO %s (row_key, type, operation, changed_by, changed_at, transaction_id, before, after) '
                     'VALUES (''{{}}'', ''insert'', ''admin:forge-history'', ''{U1}'', now(), 1, ''{{}}'', ''{{}}'')', history);
      RAISE EXCEPTION 'author SQL inserted into %', history;
    EXCEPTION WHEN insufficient_privilege THEN NULL;
    END;
  END LOOP;
  ASSERT FOUND, 'the application installs history tables';
END $$;
INSERT INTO inventory.changes_item (id, label) VALUES ('{U2}', 'history-probe');
COMMIT;"
        ),
    )
    .await?;
    let mut observer = database::observer(&postgres, database_name).await?;
    let changed_by: String = sqlx::query_scalar(
        "SELECT changed_by::text FROM inventory.changes_item_history
         WHERE type = 'insert' AND after->>'label' = 'history-probe'",
    )
    .fetch_one(&mut observer)
    .await?;
    assert_eq!(changed_by, U1);
    Ok(())
}
