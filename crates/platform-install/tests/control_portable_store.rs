//! PostgreSQL 18 tests for the control portable package/release store.

const CURRENT_DATABASE_PUBLIC_CONNECT_SQL: &str =
    include_str!("../../../test-support/fixtures/sql/current-database-public-connect.sql");
const STORE_SQL: &str = wamn_platform_install::CONTROL_PORTABLE_STORE_SQL;

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn control_portable_store_enforces_the_current_record_on_postgres() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let url = wamn_test_infrastructure::database::bootstrap_system(&postgres)
        .await
        .unwrap();
    let mut connection = wamn_postgres::connect(url.as_str()).await.unwrap();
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
    sqlx::raw_sql(sqlx::AssertSqlSafe(script))
        .execute(&mut connection)
        .await
        .expect("apply the control portable store");

    sqlx::raw_sql(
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
    )
    .execute(&mut connection)
    .await
    .expect("test the installed release record");
}
