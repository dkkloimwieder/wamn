//! Installed role constraints and the built-in administrator write.

use sqlx::Connection as _;
use wamn_env::apply_package::{ApplyPackageRequest, apply_package};
use wamn_postgres::bind_platform_principal_sql;
use wamn_principal::PlatformComponent;
use wamn_release::package_source::PackageRoot;

#[tokio::test]
#[ignore = "requires: docker"]
async fn admin_role_has_no_rows_and_authored_rows_are_grants_live() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let migration = postgres.create_project_database("project").await?;
    wamn_env::platform_migrations::install_project(
        &mut wamn_postgres::connect(migration.as_str()).await?,
    )
    .await?;
    let mut database = url::Url::parse(postgres.admin_url())?;
    database.set_path("project");
    let mut connection = wamn_postgres::connect(database.as_str()).await?;

    let scratch = wamn_test_infrastructure::scratch::ScratchRoot::create()?;
    let apply = async |package_id: &str| {
        let path = scratch.path().join(package_id);
        std::fs::create_dir_all(path.join("generated"))?;
        std::fs::create_dir_all(path.join("migrations"))?;
        std::fs::write(
            path.join("generated/wamn.json"),
            serde_json::to_vec(&serde_json::json!({
                "package": {"id": package_id, "version": "1.0.0"},
                "required_platform_policy_contract": {"id": "fixture_access", "state": "satisfied"},
                "models": {}, "connections": {}, "components": {}
            }))?,
        )?;
        let artifact_digest =
            wamn_test_infrastructure::fixture_digest::fixture_artifact_digest(&path)?;
        apply_package(ApplyPackageRequest {
            package: PackageRoot {
                path,
                artifact_digest: Some(artifact_digest),
            },
            database_url: database.as_str().to_owned(),
            migration_database_url: migration.as_str().to_owned(),
            org: "acme".parse().unwrap(),
            project: "fixture".parse().unwrap(),
            env: "dev".parse().unwrap(),
        })
        .await
    };

    sqlx::raw_sql("ALTER TABLE platform.permission RENAME TO test_permission")
        .execute(&mut connection)
        .await?;
    let missing = apply("grant_fixture").await.unwrap_err();
    let database_error = missing
        .downcast_ref::<sqlx::Error>()
        .and_then(sqlx::Error::as_database_error)
        .unwrap();
    assert_eq!(database_error.code().as_deref(), Some("55000"));
    sqlx::raw_sql("ALTER TABLE platform.test_permission RENAME TO permission")
        .execute(&mut connection)
        .await?;

    let mut transaction = connection.begin().await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(bind_platform_principal_sql(
        PlatformComponent::Provisioning,
    )))
    .execute(&mut *transaction)
    .await?;
    let authored_permissions = [
        "platform-fixture:widget/create",
        "platform-fixture:widget/get",
    ];
    sqlx::query("INSERT INTO platform.role (name) VALUES ('clerk')")
        .execute(&mut *transaction)
        .await?;
    for permission in authored_permissions {
        sqlx::query("INSERT INTO platform.permission (role_name, permission) VALUES ('clerk',$1)")
            .bind(permission)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    apply("grant_fixture").await?;
    let admin_exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM platform.role WHERE name='admin')")
            .fetch_one(&mut connection)
            .await?;
    assert!(admin_exists);
    apply("second_grant_fixture").await?;
    let permissions: Vec<String> = sqlx::query_scalar(
        "SELECT permission FROM platform.permission WHERE role_name='clerk' ORDER BY permission",
    )
    .fetch_all(&mut connection)
    .await?;
    assert_eq!(permissions, authored_permissions);
    let admin_has_permissions: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM platform.permission WHERE role_name='admin')",
    )
    .fetch_one(&mut connection)
    .await?;
    assert!(!admin_has_permissions);

    for (role, permission) in [
        ("admin", authored_permissions[1]),
        ("clerk", "platform-fixture:widget/list@2.1.0"),
    ] {
        let mut transaction = connection.begin().await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(bind_platform_principal_sql(
            PlatformComponent::Provisioning,
        )))
        .execute(&mut *transaction)
        .await?;
        let refused =
            sqlx::query("INSERT INTO platform.permission (role_name, permission) VALUES ($1,$2)")
                .bind(role)
                .bind(permission)
                .execute(&mut *transaction)
                .await
                .unwrap_err();
        let refused = refused.as_database_error().unwrap();
        assert_eq!(refused.code().as_deref(), Some("23514"));
    }
    for name in ["Clerk", "-clerk", "clerk role", &"a".repeat(65)] {
        let mut transaction = connection.begin().await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(bind_platform_principal_sql(
            PlatformComponent::Provisioning,
        )))
        .execute(&mut *transaction)
        .await?;
        let refused = sqlx::query("INSERT INTO platform.role (name) VALUES ($1)")
            .bind(name)
            .execute(&mut *transaction)
            .await
            .unwrap_err();
        assert_eq!(
            refused.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
    }
    let mut transaction = connection.begin().await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(bind_platform_principal_sql(
        PlatformComponent::Provisioning,
    )))
    .execute(&mut *transaction)
    .await?;
    sqlx::query("DELETE FROM platform.permission WHERE role_name='clerk' AND permission=$1")
        .bind(authored_permissions[0])
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    let remaining: Vec<String> = sqlx::query_scalar("SELECT permission FROM platform.permission")
        .fetch_all(&mut connection)
        .await?;
    assert_eq!(remaining, authored_permissions[1..]);
    Ok(())
}
