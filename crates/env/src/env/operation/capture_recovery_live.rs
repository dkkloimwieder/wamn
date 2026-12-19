//! Capture across package releases and partially committed migrations.

use super::{
    ApplyPackageRequest, PackageManifest, PublicationSelection, apply_package, env_sql_effects,
    require_same_capture,
};
use anyhow::{Result, ensure};
use sqlx::postgres::types::Oid;
use std::{collections::BTreeMap, fs, path::Path, time::Duration};
use wamn_cdc_reader::replication::ReplicationSource;
use wamn_event::reader::{RelationClassification, ReplicationFrame, ReplicationInput};
use wamn_package::manifest::CdcDisposition;
use wamn_release::package_source::PackageRoot;
use wamn_test_infrastructure::database;

fn release(version: &str) -> Result<PackageManifest> {
    Ok(serde_json::from_value(serde_json::json!({
        "package":{"id":"fixture","version":version},
        "models":{"item":{"schema":"fixture_app","table":"item","owner":"fixture",
            "default_sort":{"field":"id","direction":"ascending"},
            "audit_log":{"columns":[],"retention":"none"},"operations":{}}},
        "connections":{},"components":{}
    }))?)
}

fn request(
    project: &database::Project,
    root: &Path,
    manifest: &PackageManifest,
) -> Result<ApplyPackageRequest> {
    fs::create_dir_all(root.join("generated"))?;
    fs::create_dir_all(root.join("migrations"))?;
    let bytes = serde_json::to_vec(manifest)?;
    fs::write(root.join(wamn_build_output::COMPILED_MANIFEST), &bytes)?;
    fs::write(
        root.join("migrations/0001_create.sql"),
        "CREATE TABLE fixture_app.item(id int PRIMARY KEY)",
    )?;
    Ok(ApplyPackageRequest {
        package: PackageRoot {
            path: root.to_owned(),
            artifact_digest: Some(wamn_digest::bytes_sha256(&bytes)),
        },
        database_url: database::database_admin_url(&project.postgres, &project.database)?.into(),
        migration_database_url: project.login_url(wamn_role::MIGRATION_ROLE)?.into(),
        org: "acme".parse()?,
        project: "billing".parse()?,
        env: "dev".parse()?,
    })
}

async fn publication(observer: &mut sqlx::PgConnection) -> Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT pubname::text FROM pg_publication WHERE pubowner = $1::text::regrole",
    )
    .bind(wamn_role::CDC_LOGIN)
    .fetch_one(observer)
    .await?)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn replaced_table_remains_readable_after_failed_apply() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let installed = release("1.0.0")?;
    apply_package(request(&project, root, &installed)?).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let name = publication(&mut observer).await?;
    let mut admin = project.admin().await?;
    // CloudNativePG owns membership in deployment. Apply its selected table here.
    let publish = format!(
        "ALTER PUBLICATION {} SET TABLE ONLY fixture_app.item",
        postgres_protocol::escape::escape_identifier(&name)
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(publish.as_str()))
        .execute(&mut admin)
        .await?;
    let oid = || sqlx::query_scalar::<_, Oid>("SELECT 'fixture_app.item'::regclass::oid");
    let original = oid().fetch_one(&mut observer).await?;
    fs::write(
        root.join("migrations/0002_replace.sql"),
        "DROP TABLE fixture_app.item; CREATE TABLE fixture_app.item(id int PRIMARY KEY)",
    )?;
    fs::write(root.join("migrations/0003_fail.sql"), "SELECT 1 / 0")?;
    let failed = apply_package(request(&project, root, &release("2.0.0")?)?)
        .await
        .unwrap_err();
    ensure!(
        matches!(
            failed.downcast_ref::<sqlx::migrate::MigrateError>(),
            Some(sqlx::migrate::MigrateError::ExecuteMigration(_, 3))
        ),
        "expected migration 3 to fail"
    );
    let replacement = oid().fetch_one(&mut observer).await?;
    assert_ne!(original, replacement);

    let mut selection = PublicationSelection::from_manifests([&installed]);
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let invalid =
        env_sql_effects::retain_publishable_tables(owner.as_str(), &name, &mut selection.tables)
            .await?;
    ensure!(invalid.is_empty());
    assert_eq!(
        selection.tables,
        wamn_package::package_schema::captured_tables(&installed).collect::<Vec<_>>()
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(publish.as_str()))
        .execute(&mut admin)
        .await?;
    let capture = project.login_url(wamn_role::CDC_LOGIN)?;
    crate::capture_sql::apply_cdc_sql(
        owner.as_str(),
        capture.as_str(),
        &selection.schemas,
        &name,
        &project.database,
        &selection.tables,
    )
    .await?;
    let members: Vec<Oid> = sqlx::query_scalar("SELECT prrelid FROM pg_publication_rel JOIN pg_publication ON prpubid=pg_publication.oid WHERE pubname=$1")
        .bind(&name).fetch_all(&mut observer).await?;
    let maps: Vec<(Oid, String, String, String)> = sqlx::query_as(
        "SELECT relation_oid,table_name,package_id,entity_id FROM fixture_app.wamn_entity",
    )
    .fetch_all(&mut observer)
    .await?;
    eprintln!(
        "original={original:?} replacement={replacement:?} publication={members:?} mappings={maps:?}"
    );
    assert!(members.contains(&replacement));
    let source = ReplicationSource::prepare(capture.as_str(), name)
        .await
        .map_err(|_| anyhow::anyhow!("reader preparation failed"))?;
    #[expect(
        clippy::default_trait_access,
        reason = "the reader does not re-export its cancellation token"
    )]
    let mut session = source
        .open(Default::default())
        .await
        .map_err(|e| anyhow::anyhow!("reader open failed {:?}", e.fate))?;
    sqlx::query("INSERT INTO fixture_app.item VALUES (42)")
        .execute(&mut admin)
        .await?;
    let read = tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(frame) = session.next_frame().await? {
            if let ReplicationFrame::Row {
                schema,
                table,
                relation_oid,
                ..
            } = frame
            {
                eprintln!("reader relation={relation_oid} table={schema}.{table}");
                assert_eq!(relation_oid, replacement.0);
                return session
                    .relation_classification(&schema, relation_oid)
                    .await
                    .map(Some);
            }
        }
        Ok(None)
    })
    .await?;
    session.shutdown().await;
    eprintln!(
        "reader classification={:?}",
        read.as_ref().map_err(|e| &e.fate)
    );
    assert!(
        matches!(read, Ok(Some(RelationClassification::Entity { package_id, entity_id }))
        if package_id == installed.package.id && installed.models.contains_key(entity_id.as_str()))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn surviving_excluded_table_cannot_return_as_captured() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let mut initial = release("1.0.0")?;
    initial.models.get_mut("item").unwrap().cdc = Some(CdcDisposition::Excluded);
    apply_package(request(&project, root, &initial)?).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let name = publication(&mut observer).await?;
    let oid = || sqlx::query_scalar::<_, Oid>("SELECT 'fixture_app.item'::regclass::oid");
    let original = oid().fetch_one(&mut observer).await?;
    let mut removed = release("2.0.0")?;
    removed.models.clear();
    require_same_capture(&initial, &removed)?;
    apply_package(request(&project, root, &removed)?).await?;
    assert_eq!(oid().fetch_one(&mut observer).await?, original);

    let next = release("3.0.0")?;
    let manifests = BTreeMap::from([(next.package.id.clone(), next)]);
    let returning = &manifests[&initial.package.id];
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let check = match require_same_capture(&removed, returning) {
        Ok(()) => {
            env_sql_effects::require_published_capture(owner.as_str(), &name, &manifests).await
        }
        err => err,
    };
    let refused = match check {
        Err(error) if error.is::<sqlx::Error>() => return Err(error),
        Err(_) => true,
        Ok(()) => false,
    };
    eprintln!("table={original:?} excluded to captured refused before migration={refused}");
    if !refused {
        apply_package(request(&project, root, returning)?).await?;
        let selected = PublicationSelection::from_manifests([returning]);
        eprintln!(
            "returning release applied, selected tables={:?}",
            selected.tables
        );
    }
    assert!(
        refused,
        "capture must remain fixed while the table survives"
    );
    Ok(())
}
