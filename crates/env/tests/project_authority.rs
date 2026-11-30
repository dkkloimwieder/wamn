//! The App login can read platform authorization and configuration rows.
//! It cannot write those rows or access platform history.
//!
//! Each test uses its own PostgreSQL server. The project chart supplies the
//! migration login for setup and the App login for the authorization tests.

use std::fmt::Write as _;

use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::transaction_identity_sql;
use wamn_test_infrastructure::identity;

/// The user the seeded rows belong to.
const U1: &str = "11111111-1111-1111-1111-111111111111";
/// An unused user id for the refused inserts.
const U2: &str = "22222222-2222-2222-2222-222222222222";
/// A number sequence of [`APP`].
const SEQUENCE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
/// The application that owns [`SEQUENCE`].
const APP: &str = "receiving";
/// The pinned `wamn:provisioning` id, the row a project must not create.
const PROVISIONING: &str = "770df186-ac15-579e-b46b-c297cae2011b";

/// Seed the project as its database owner and return the App login name.
fn prelude() -> (&'static str, String) {
    let app_generation = WorkloadRoleFamily::App.login_name();
    let migration_login = WorkloadRoleFamily::Migration.login_name();
    let mut script = format!("SET ROLE {migration_login};\n");
    let bind = transaction_identity_sql(
        &U1.parse().unwrap(),
        "",
        "fixture",
        Some("admin:seed-authority-fixture"),
        None,
    );
    writeln!(
        script,
        r#"
BEGIN;
{bind};
INSERT INTO platform."user" (id, issuer, sub, type, email)
  VALUES ('{U1}','https://fixture.example','{U1}','user','u1@t1');
INSERT INTO platform.role (name) VALUES ('admin'),('auditor');
INSERT INTO platform.user_role (user_id, role_name) VALUES ('{U1}','admin');
INSERT INTO platform.permission (role_name, permission) VALUES ('auditor','platform-fixture:widget/get');
INSERT INTO platform.number_sequence (id, app, name, pattern) VALUES
  ('{SEQUENCE}','{APP}','purchase_order','P-{{seq:po,width=8}}');
COMMIT;"#
    )
    .expect("writing to a String cannot fail");
    (app_generation, script)
}

/// The relations the trust chain resolves `app.user_id` / `app.role` from, the
/// environment status, and the platform configuration tables are readable
/// through `wamn_app` and writable by nobody through it: author SQL that could
/// insert its own `user_role` row could change the input to its own
/// generated policies, and author SQL that could
/// write `number_counter` would break gapless numbering.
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

    let (app_generation, mut script) = prelude();
    let bind = transaction_identity_sql(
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
{bind};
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
    'INSERT INTO platform."user" (id, issuer, sub, type, email, display_name) VALUES (''{PROVISIONING}'', ''wamn:platform'', ''{PROVISIONING}'', ''platform'', ''provisioning@example.invalid'', ''wamn:provisioning'')',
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
    'INSERT INTO platform.number_counter (sequence_id, counter, key_value, value) VALUES (''{SEQUENCE}'', ''po'', '''', 100)',
    'UPDATE platform.number_counter SET value = 1',
    'DELETE FROM platform.number_counter',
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
    let mut connection = wamn_postgres::connect(url.as_str()).await.unwrap();
    wamn_test_infrastructure::database::execute(&mut connection, &script)
        .await
        .unwrap();
}

/// An App generation cannot read or write history tables of `platform`.
///
/// These history tables have no row security, so `42501` here means that
/// the caller lacks the privilege to write an entry.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn author_sql_reads_and_writes_no_history_table() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let url = identity::project(&postgres, "project_history").await;

    let (app_generation, mut script) = prelude();
    let bind = transaction_identity_sql(
        &U1.parse().unwrap(),
        "",
        "fixture",
        Some("admin:authority-fixture"),
        None,
    );
    writeln!(
        script,
        r"
BEGIN;
{bind};
SET LOCAL ROLE {app_generation};

DO $$
DECLARE history text; operation text; probe_sql text;
BEGIN
  ASSERT current_user = '{app_generation}',
    'the project authority is the prepared App generation';
  FOR history IN
    SELECT DISTINCT format('%I.%I', n.nspname, c.relname || '_history')
    FROM pg_trigger t
    JOIN pg_class c ON c.oid = t.tgrelid
    JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'platform' AND t.tgfoid = 'wamn_history.log_row_change()'::regprocedure
  LOOP
    FOREACH operation IN ARRAY ARRAY['SELECT','INSERT','UPDATE','DELETE','TRUNCATE'] LOOP
      ASSERT NOT has_table_privilege('wamn_app'::name, history, operation),
        format('wamn_app holds table %s on %s', operation, history);
    END LOOP;
    FOREACH operation IN ARRAY ARRAY['SELECT','INSERT','UPDATE'] LOOP
      ASSERT NOT has_any_column_privilege('wamn_app'::name, history, operation),
        format('wamn_app holds column %s on %s', operation, history);
    END LOOP;
    FOREACH probe_sql IN ARRAY ARRAY[
      format('SELECT count(*) FROM %s', history),
      format('INSERT INTO %s (row_key, type, operation, changed_by, changed_at, transaction_id, before, after) '
             'VALUES (''{{}}'', ''delete'', ''admin:forge-history'', ''{U1}'', now(), 1, ''{{}}'', ''{{}}'')', history)
    ] LOOP
      BEGIN
        EXECUTE probe_sql;
        RAISE EXCEPTION 'author SQL reached a platform history table: %', probe_sql;
      EXCEPTION WHEN insufficient_privilege THEN NULL;
      END;
    END LOOP;
  END LOOP;
  ASSERT FOUND, 'the platform schema installs history triggers';
END $$;

ROLLBACK;"
    )
    .expect("writing to a String cannot fail");
    let mut connection = wamn_postgres::connect(url.as_str()).await.unwrap();
    wamn_test_infrastructure::database::execute(&mut connection, &script)
        .await
        .unwrap();
}
