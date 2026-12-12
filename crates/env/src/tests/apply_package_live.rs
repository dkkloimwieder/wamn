//! Package schema application against PostgreSQL.

use std::path::Path;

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
async fn a_model_can_leave_and_rejoin_capture_on_the_same_table() -> anyhow::Result<()> {
    use wamn_test_infrastructure::database;
    let project = database::project().await?;
    let owner = database::database_admin_url(&project.postgres, &project.database)?;
    let migration = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let scratch = tempfile::tempdir()?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let mut admin = project.admin().await?;
    let mut original = None;
    for (version, excluded) in [("1.0.0", false), ("1.0.1", true), ("1.0.2", false)] {
        let package = write_package(
            scratch.path(),
            "first",
            "item",
            version,
            "CREATE TABLE fixture_app.item(id int PRIMARY KEY)",
        )?;
        if excluded {
            let path = package.path.join(COMPILED_MANIFEST);
            let mut manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            manifest["models"]["item"]["cdc"] = "excluded".into();
            std::fs::write(path, serde_json::to_vec(&manifest)?)?;
        }
        let changes = apply_package::apply_package(ApplyPackageRequest {
            package,
            database_url: owner.to_string(),
            migration_database_url: migration.to_string(),
            org: "acme".parse()?,
            project: "billing".parse()?,
            env: "dev".parse()?,
        })
        .await?;
        if excluded {
            // The fixture has no running reader. Pending WAL must block exclusion.
            let publication: String = sqlx::query_scalar(
                "SELECT slot_name::text FROM pg_replication_slots
                 WHERE database=current_database() AND plugin='pgoutput'",
            )
            .fetch_one(&mut observer)
            .await?;
            tokio::time::pause();
            let waiting =
                crate::env_sql_effects::finish_exclusions(&mut admin, Some(&publication), &changes)
                    .await;
            tokio::time::resume();
            assert!(waiting.is_err());
            let still_captured: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM fixture_app.wamn_entity WHERE relation_oid='fixture_app.item'::regclass)"
            ).fetch_one(&mut observer).await?;
            assert!(still_captured);
        }
        crate::env_sql_effects::finish_exclusions(&mut admin, None, &changes).await?;
        let (oid, entity, exclusion): (sqlx::postgres::types::Oid, bool, bool) = sqlx::query_as(
            "SELECT oid,
                EXISTS (SELECT FROM fixture_app.wamn_entity WHERE relation_oid=c.oid AND package_id='first' AND entity_id='item'),
                EXISTS (SELECT FROM fixture_app.wamn_cdc_exclusion WHERE relation_oid=c.oid AND package_id='first' AND relation_id='item')
             FROM pg_class c WHERE oid='fixture_app.item'::regclass",
        ).fetch_one(&mut observer).await?;
        assert_eq!(*original.get_or_insert(oid), oid);
        assert_eq!((entity, exclusion), (!excluded, excluded));
    }
    Ok(())
}
