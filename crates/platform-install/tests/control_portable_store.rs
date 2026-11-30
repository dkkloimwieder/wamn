//! PostgreSQL 18 tests for the control portable package/release store.

use std::io::Write as _;
use std::process::{Command, Stdio};

const CURRENT_DATABASE_PUBLIC_CONNECT_SQL: &str =
    include_str!("../../../test-support/fixtures/sql/current-database-public-connect.sql");
const STORE_SQL: &str = wamn_platform_install::CONTROL_PORTABLE_STORE_SQL;

fn psql(url: &str, script: &str) -> std::process::Output {
    let mut child = Command::new("psql")
        .arg(url)
        .args([
            "-v",
            "ON_ERROR_STOP=1",
            "-v",
            "VERBOSITY=verbose",
            "-q",
            "-f",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn psql");
    child
        .stdin
        .take()
        .expect("psql stdin")
        .write_all(script.as_bytes())
        .expect("write psql script");
    child.wait_with_output().expect("wait for psql")
}

fn psql_ok(url: &str, stage: &str, script: &str) -> String {
    let output = psql(url, script);
    assert!(
        output.status.success(),
        "{stage} failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[tokio::test]
#[ignore = "requires: docker, bin:psql, bin:helm"]
async fn control_portable_store_enforces_the_current_record_on_postgres() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let url = wamn_test_infrastructure::database::bootstrap_system(&postgres)
        .await
        .unwrap()
        .to_string();
    let mut script = String::from(CURRENT_DATABASE_PUBLIC_CONNECT_SQL);
    script.push_str(
        "DROP SCHEMA IF EXISTS catalog CASCADE;\n\
         DROP SCHEMA IF EXISTS wamn_run CASCADE;\n\
         DROP SCHEMA IF EXISTS wamn_authority CASCADE;\n",
    );
    script.push_str("SET ROLE wamn_system;\n");
    script.push_str(&wamn_postgres::record_history_sql());
    script.push_str(
        "\nCREATE SCHEMA catalog AUTHORIZATION wamn_system;\n\
         CREATE TABLE catalog.grant_test (id integer);\n\
         ALTER TABLE catalog.grant_test ENABLE ROW LEVEL SECURITY;\n\
         ALTER TABLE catalog.grant_test FORCE ROW LEVEL SECURITY;\n\
         GRANT SELECT ON catalog.grant_test TO PUBLIC;\n",
    );
    script.push_str(STORE_SQL);
    script.push_str("\nRESET ROLE;\n");
    psql_ok(&url, "apply the control portable store", &script);

    psql_ok(
        &url,
        "test the installed release record",
        r"
SET ROLE wamn_system;
DO $shape$
DECLARE
  rls_gap text;
  public_acl text;
BEGIN
  ASSERT EXISTS (
    SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
     WHERE n.nspname IN ('catalog', 'wamn_run') AND c.relkind = 'r'
  ), 'expected a portable-store relation';

  SELECT string_agg(n.nspname || '.' || c.relname, ', ' ORDER BY 1) INTO rls_gap
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
   WHERE n.nspname IN ('catalog', 'wamn_run') AND c.relkind = 'r'
     AND NOT (c.relrowsecurity AND c.relforcerowsecurity);
  ASSERT rls_gap IS NULL, format('RLS base grants missing: %s', rls_gap);

  SELECT string_agg(n.nspname || '.' || c.relname || ':' || acl.privilege_type,
                    ', ' ORDER BY 1) INTO public_acl
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    CROSS JOIN LATERAL aclexplode(c.relacl) acl
   WHERE n.nspname IN ('catalog', 'wamn_run') AND acl.grantee = 0;
  ASSERT public_acl IS NULL, format('PUBLIC table authority survived: %s', public_acl);

  ASSERT NOT EXISTS (
    SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
     WHERE n.nspname IN ('catalog', 'wamn_run') AND c.relkind = 'r'
       AND pg_get_userbyid(c.relowner) <> 'wamn_system'
  ), 'a portable-store relation has the wrong owner';
END
$shape$;

RESET ROLE;
",
    );
}
