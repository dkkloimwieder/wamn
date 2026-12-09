//! Package schema application against PostgreSQL.

use std::path::Path;

use anyhow::ensure;
use wamn_build_output::COMPILED_MANIFEST;
use wamn_release::package_source::PackageRoot;

use crate::apply_package::{self, ApplyPackageRequest};

fn write_package(
    scratch: &Path,
    name: &str,
    entity: &str,
    version: &str,
    initial: &str,
) -> anyhow::Result<PackageRoot> {
    let root = scratch.join(name);
    std::fs::create_dir_all(root.join("generated"))?;
    std::fs::create_dir_all(root.join("migrations/notes"))?;
    std::fs::write(root.join("migrations/README.md"), "migration notes")?;
    let manifest = serde_json::json!({"package":{"id":name,"version":version},
        "models":{(entity):{"schema":"fixture_app","table":"item","owner":name,
            "default_sort":{"field":"id","direction":"ascending"},
            "audit_log":{"columns":[],"retention":"none"},"operations":{}}},
        "connections":{},"components":{}});
    std::fs::write(root.join(COMPILED_MANIFEST), serde_json::to_vec(&manifest)?)?;
    std::fs::write(root.join("migrations/0001_initial.up.sql"), initial)?;
    std::fs::write(
        root.join("migrations/0001_initial.down.sql"),
        "DROP TABLE fixture_app.item",
    )?;
    Ok(PackageRoot {
        path: root,
        artifact_digest: Some(
            (format!("sha256:{}", "a".repeat(64)))
                .parse::<wamn_digest::Digest>()
                .unwrap(),
        ),
    })
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn package_apply_refuses_rebinding_an_existing_relation() -> anyhow::Result<()> {
    const INITIAL: &str = "CREATE TABLE fixture_app.item(id int PRIMARY KEY)";
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let migration =
        wamn_test_infrastructure::database::bootstrap_project(&postgres, "project").await?;
    crate::project_setup::install_project(
        &mut wamn_postgres::connect(migration.as_str()).await?,
        "project",
    )
    .await?;
    let migration_input = String::from(migration);
    let mut database = url::Url::parse(postgres.admin_url())?;
    database.set_path("project");
    let scratch = tempfile::tempdir()?;
    let request = async |package| {
        apply_package::apply_package(ApplyPackageRequest {
            package,
            database_url: database.as_str().to_owned(),
            migration_database_url: migration_input.clone(),
            org: "mapping".parse().unwrap(),
            project: "fixture".parse().unwrap(),
            env: "dev".parse().unwrap(),
        })
        .await
    };
    request(write_package(
        scratch.path(),
        "first",
        "item",
        "1.0.0",
        INITIAL,
    )?)
    .await?;
    let mut admin = wamn_postgres::connect(database.as_str()).await?;
    let original: sqlx::postgres::types::Oid =
        sqlx::query_scalar("SELECT 'fixture_app.item'::regclass::oid")
            .fetch_one(&mut admin)
            .await?;
    for package in [
        write_package(scratch.path(), "second", "item", "1.0.0", "SELECT 1")?,
        write_package(scratch.path(), "first", "replacement", "2.0.0", INITIAL)?,
    ] {
        assert!(request(package).await.is_err());
        let (oid, original_mapping): (sqlx::postgres::types::Oid,bool) = sqlx::query_as(
            "SELECT relation_oid::oid, package_id='first' AND entity_id='item' FROM fixture_app.wamn_entity WHERE relation_oid='fixture_app.item'::regclass")
            .fetch_one(&mut admin).await?;
        assert_eq!(oid, original);
        assert!(original_mapping);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn package_apply_keeps_revision_odd_until_a_deploy_succeeds() -> anyhow::Result<()> {
    use sqlx::migrate::MigrateError;
    use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
    use wamn_test_infrastructure::database;

    const CREATE_TABLE: &str = "CREATE TABLE fixture_app.item(id int PRIMARY KEY)";
    const CHANGE_TYPE: &str = "DO $$
        BEGIN
            IF NOT EXISTS (SELECT 1 FROM wamn_authority.project_schema_revision
                           WHERE singleton AND revision % 2 = 1) THEN
                RAISE EXCEPTION 'the schema revision must be odd before the type change';
            END IF;
        END;
        $$;
        ALTER TABLE fixture_app.item ALTER COLUMN id TYPE bigint;";
    const READ_REVISION: &str =
        "SELECT revision FROM wamn_authority.project_schema_revision WHERE singleton";
    let project = database::project().await?;
    let url = project.login_url(WorkloadRoleFamily::Migration.login_name())?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let scratch = tempfile::tempdir()?;
    let apply = async |package| {
        apply_package::apply_package(ApplyPackageRequest {
            package,
            database_url: url.as_str().to_owned(),
            migration_database_url: url.as_str().to_owned(),
            org: "acme".parse()?,
            project: "billing".parse()?,
            env: "dev".parse()?,
        })
        .await
    };
    let before: i64 = sqlx::query_scalar(READ_REVISION)
        .fetch_one(&mut observer)
        .await?;
    apply(write_package(
        scratch.path(),
        "first",
        "item",
        "1.0.0",
        CREATE_TABLE,
    )?)
    .await?;
    let installed: i64 = sqlx::query_scalar(READ_REVISION)
        .fetch_one(&mut observer)
        .await?;
    ensure!(
        installed > before && installed % 2 == 0,
        "package apply did not publish a higher even revision"
    );

    let upgrade = |directory: &str, version, last_migration| -> anyhow::Result<_> {
        let package = write_package(
            &scratch.path().join(directory),
            "first",
            "item",
            version,
            CREATE_TABLE,
        )?;
        let migrations = package.path.join("migrations");
        std::fs::write(migrations.join("0002_change.up.sql"), CHANGE_TYPE)?;
        std::fs::write(migrations.join("0003_finish.up.sql"), last_migration)?;
        Ok(package)
    };
    let failure = apply(upgrade("broken", "1.1.0", "SELECT 1 / 0")?)
        .await
        .expect_err("the failing package migration must refuse the deploy");
    ensure!(
        matches!(
            failure.downcast_ref::<MigrateError>(),
            Some(MigrateError::ExecuteMigration(..))
        ),
        "the package did not fail in migration execution"
    );
    let changed: bool = sqlx::query_scalar(
        "SELECT atttypid = 'pg_catalog.int8'::regtype FROM pg_catalog.pg_attribute
         WHERE attrelid = 'fixture_app.item'::regclass AND attname = 'id'",
    )
    .fetch_one(&mut observer)
    .await?;
    ensure!(changed, "the earlier schema change did not commit");
    let interrupted: i64 = sqlx::query_scalar(READ_REVISION)
        .fetch_one(&mut observer)
        .await?;
    ensure!(
        interrupted > installed && interrupted % 2 == 1,
        "the failed deployment left cache reuse enabled"
    );

    apply(upgrade("repaired", "1.2.0", "SELECT 1")?).await?;
    let recovered: i64 = sqlx::query_scalar(READ_REVISION)
        .fetch_one(&mut observer)
        .await?;
    ensure!(
        recovered > interrupted && recovered % 2 == 0,
        "successful recovery did not enable cache reuse"
    );
    Ok(())
}
