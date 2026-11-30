//! Platform security definers keep restricted authority.

use wamn_test_infrastructure::{containers::start_postgres, database};

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn platform_security_definers_have_restricted_authority() {
    security_definer_rules(false).await;
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn project_platform_security_definers_have_restricted_authority() {
    security_definer_rules(true).await;
}

async fn security_definer_rules(project: bool) {
    let postgres = start_postgres().await.unwrap();
    let url = if project {
        database::bootstrap_project(&postgres, "platform_logins")
            .await
            .unwrap()
    } else {
        database::bootstrap_system(&postgres).await.unwrap()
    };
    let mut connection = wamn_postgres::connect(url.as_str()).await.unwrap();
    let existing_schemas: Vec<String> =
        sqlx::query_scalar("SELECT nspname::text FROM pg_namespace")
            .fetch_all(&mut connection)
            .await
            .unwrap();
    if project {
        wamn_env::project_setup::install_project(&mut connection)
            .await
            .unwrap();
    } else {
        wamn_platform_install::provision_system::install_control_store(&mut connection)
            .await
            .unwrap();
    }

    // The product bootstrap defines the schema set, including schemas added later.
    let violations: Vec<String> = sqlx::query_scalar(
        "SELECT p.oid::regprocedure::text FROM pg_proc p
         JOIN pg_namespace n ON n.oid=p.pronamespace
         WHERE p.prosecdef AND n.nspname <> ALL($1::text[])
           AND (p.proowner <> (SELECT datdba FROM pg_database WHERE datname = current_database())
                OR NOT EXISTS (SELECT FROM pg_options_to_table(p.proconfig)
                               WHERE option_name='search_path' AND option_value='pg_catalog')
                OR EXISTS (SELECT FROM aclexplode(COALESCE(p.proacl,acldefault('f',p.proowner))) a
                           WHERE (a.grantee=0 AND a.privilege_type='EXECUTE')
                              OR (a.grantee<>p.proowner AND a.is_grantable)))",
    )
    .bind(&existing_schemas)
    .fetch_all(&mut connection)
    .await
    .unwrap();
    assert!(
        violations.is_empty(),
        "platform functions expose definer authority: {violations:?}"
    );
}
