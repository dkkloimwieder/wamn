//! Capture across package releases and partially committed migrations.

use super::{
    ApplyPackageRequest, CaptureChange, PackageManifest, PublicationSelection, apply_package,
    env_sql_effects,
};
use anyhow::{Result, ensure};
use sqlx::postgres::types::Oid;
use std::{fs, path::Path, time::Duration};
use wamn_cdc_reader::replication::ReplicationSource;
use wamn_event::reader::{RelationClassification, ReplicationFrame, ReplicationInput};
use wamn_package::manifest::CdcDisposition;
use wamn_release::package_source::PackageRoot;
use wamn_test_infrastructure::database;

pub(super) fn release(version: &str) -> Result<PackageManifest> {
    Ok(serde_json::from_value(serde_json::json!({
        "package":{"id":"fixture","version":version},
        "models":{"item":{"schema":"fixture_app","table":"item","owner":"fixture",
            "default_sort":{"field":"id","direction":"ascending"},
            "audit_log":{"columns":[],"retention":"none"},"operations":{}}},
        "connections":{},"components":{}
    }))?)
}

pub(super) fn request<'a>(
    project: &database::Project,
    root: &Path,
    manifest: &PackageManifest,
    previous: Option<&'a PackageManifest>,
) -> Result<ApplyPackageRequest<'a>> {
    fs::create_dir_all(root.join("generated"))?;
    fs::create_dir_all(root.join("migrations"))?;
    let bytes = serde_json::to_vec(manifest)?;
    fs::write(root.join(wamn_build_output::COMPILED_MANIFEST), &bytes)?;
    fs::write(
        root.join("migrations/0001_create.sql"),
        "CREATE TABLE fixture_app.item(id int PRIMARY KEY)",
    )?;
    Ok(ApplyPackageRequest {
        previous,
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

pub(super) async fn publication(observer: &mut sqlx::PgConnection) -> Result<String> {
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
    let mut installed = release("1.0.0")?;
    let mut other = installed.models["item"].clone();
    other.table = "other".parse()?;
    installed.models.insert(other.table.clone(), other);
    let initial = request(&project, root, &installed, None)?;
    fs::write(
        root.join("migrations/0002_other.sql"),
        "CREATE TABLE fixture_app.other(id int PRIMARY KEY)",
    )?;
    apply_package(initial).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let name = publication(&mut observer).await?;
    let mut admin = project.admin().await?;
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    // CloudNativePG applies the selected members in deployment.
    let publish = |selection: &PublicationSelection| {
        use postgres_protocol::escape::escape_identifier;
        let members = selection
            .tables
            .iter()
            .map(|table| {
                format!(
                    "ONLY {}.{}",
                    escape_identifier(table.schema.as_str()),
                    escape_identifier(table.name.as_str())
                )
            })
            .collect::<Vec<_>>();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "ALTER PUBLICATION {} SET TABLE {}",
            escape_identifier(&name),
            members.join(", ")
        )))
    };
    let initial = PublicationSelection::from_manifests(owner.as_str(), &name, [&installed]).await?;
    let mut migration = wamn_postgres::connect(owner.as_str()).await?;
    crate::capture_sql::install_event_triggers(&mut migration, &initial.tables).await?;
    publish(&initial).execute(&mut admin).await?;
    let oid = || sqlx::query_scalar::<_, Oid>("SELECT 'fixture_app.item'::regclass::oid");
    let original = oid().fetch_one(&mut observer).await?;
    fs::write(
        root.join("migrations/0003_replace.sql"),
        "DROP TABLE fixture_app.item; CREATE TABLE fixture_app.item(id int PRIMARY KEY)",
    )?;
    fs::write(root.join("migrations/0004_fail.sql"), "SELECT 1 / 0")?;
    let mut next = release("2.0.0")?;
    next.models.clone_from(&installed.models);
    let failed = apply_package(request(&project, root, &next, Some(&installed))?)
        .await
        .unwrap_err();
    ensure!(
        matches!(
            failed.downcast_ref::<sqlx::migrate::MigrateError>(),
            Some(sqlx::migrate::MigrateError::ExecuteMigration(_, 4))
        ),
        "expected migration 4 to fail"
    );
    let replacement = oid().fetch_one(&mut observer).await?;
    assert_ne!(original, replacement);

    let mut selection =
        PublicationSelection::from_manifests(owner.as_str(), &name, [&installed]).await?;
    let invalid = env_sql_effects::retain_publishable_tables(
        owner.as_str(),
        &selection.published,
        &mut selection.tables,
    )
    .await?;
    ensure!(invalid.is_empty());
    publish(&selection).execute(&mut admin).await?;

    // An ordinary refresh before retry must also leave the unmapped OID out.
    let refresh = PublicationSelection::from_manifests(owner.as_str(), &name, [&installed]).await?;
    assert_eq!(refresh.tables, selection.tables);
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
    let source = ReplicationSource::prepare(capture.as_str(), name.clone())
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
    sqlx::raw_sql(
        "INSERT INTO fixture_app.item VALUES (42); INSERT INTO fixture_app.other VALUES (42)",
    )
    .execute(&mut migration)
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
                let classification = session
                    .relation_classification(&schema, relation_oid)
                    .await?;
                assert!(matches!(
                    classification,
                    RelationClassification::Entity { package_id, entity_id }
                    if package_id == installed.package.id && entity_id == table.as_ref()
                ));
                if table.as_ref() == "other" {
                    return Ok::<_, wamn_event::reader::SessionFailure>(true);
                }
            }
        }
        Ok(false)
    })
    .await?;
    session.shutdown().await;
    assert!(matches!(read, Ok(true)));

    fs::write(root.join("migrations/0004_fail.sql"), "SELECT 1")?;
    apply_package(request(&project, root, &next, Some(&installed))?).await?;
    let retry = PublicationSelection::from_manifests(owner.as_str(), &name, [&next]).await?;
    publish(&retry).execute(&mut admin).await?;
    let mapped: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM pg_publication_rel r JOIN pg_publication p ON p.oid=r.prpubid
            JOIN fixture_app.wamn_entity m ON m.relation_oid=r.prrelid
            WHERE p.pubname=$1 AND r.prrelid=$2 AND m.package_id=$3 AND m.entity_id='item'
         ) AND EXISTS (SELECT FROM fixture_app.wamn_entity WHERE relation_oid=$4)",
    )
    .bind(&name)
    .bind(replacement)
    .bind(next.package.id.as_str())
    .bind(original)
    .fetch_one(&mut observer)
    .await?;
    assert!(mapped);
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
    apply_package(request(&project, root, &initial, None)?).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let oid = || sqlx::query_scalar::<_, Oid>("SELECT 'fixture_app.item'::regclass::oid");
    let original = oid().fetch_one(&mut observer).await?;
    let mut removed = release("2.0.0")?;
    removed.models.clear();
    apply_package(request(&project, root, &removed, Some(&initial))?).await?;
    assert_eq!(oid().fetch_one(&mut observer).await?, original);
    let digest = || {
        sqlx::query_scalar::<_, String>(
            "SELECT artifact_digest FROM catalog.package WHERE package_id=$1",
        )
        .bind(removed.package.id.as_str())
    };
    let installed = digest().fetch_one(&mut observer).await?;

    let next = release("3.0.0")?;
    let error = apply_package(request(&project, root, &next, Some(&removed))?)
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<CaptureChange>().is_some());
    assert_eq!(digest().fetch_one(&mut observer).await?, installed);
    assert_eq!(oid().fetch_one(&mut observer).await?, original);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn surviving_excluded_table_can_return_as_excluded() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let mut initial = release("1.0.0")?;
    initial.models.get_mut("item").unwrap().cdc = Some(CdcDisposition::Excluded);
    apply_package(request(&project, root, &initial, None)?).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let oid = || sqlx::query_scalar::<_, Oid>("SELECT 'fixture_app.item'::regclass::oid");
    let original = oid().fetch_one(&mut observer).await?;
    let mut removed = release("2.0.0")?;
    removed.models.clear();
    apply_package(request(&project, root, &removed, Some(&initial))?).await?;

    let mut next = release("3.0.0")?;
    next.models = initial.models;
    apply_package(request(&project, root, &next, Some(&removed))?).await?;
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let name = publication(&mut observer).await?;
    let selection = PublicationSelection::from_manifests(owner.as_str(), &name, [&next]).await?;
    assert!(selection.tables.is_empty());
    assert_eq!(oid().fetch_one(&mut observer).await?, original);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn dropped_excluded_table_can_return_as_captured() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let mut initial = release("1.0.0")?;
    initial.models.get_mut("item").unwrap().cdc = Some(CdcDisposition::Excluded);
    apply_package(request(&project, root, &initial, None)?).await?;
    let mut removed = release("2.0.0")?;
    removed.models.clear();
    fs::write(
        root.join("migrations/0002_drop.sql"),
        "DROP TABLE fixture_app.item",
    )?;
    apply_package(request(&project, root, &removed, Some(&initial))?).await?;

    let next = release("3.0.0")?;
    fs::copy(
        root.join("migrations/0001_create.sql"),
        root.join("migrations/0003_recreate.sql"),
    )?;
    apply_package(request(&project, root, &next, Some(&removed))?).await?;
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let name = publication(&mut observer).await?;
    let selection = PublicationSelection::from_manifests(owner.as_str(), &name, [&next]).await?;
    assert_eq!(
        selection.tables,
        wamn_package::package_schema::captured_tables(&next).collect::<Vec<_>>()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn retry_captures_new_model_after_failed_upgrade() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let initial = release("1.0.0")?;
    apply_package(request(&project, root, &initial, None)?).await?;
    let mut next = release("2.0.0")?;
    let mut other = next.models["item"].clone();
    other.table = "other".parse()?;
    next.models.insert(other.table.clone(), other);
    fs::write(
        root.join("migrations/0002_other.sql"),
        "CREATE TABLE fixture_app.other(id int PRIMARY KEY)",
    )?;
    let attempt = request(&project, root, &next, Some(&initial))?;
    let migration = root.join("migrations/0003_fail.sql");
    fs::write(&migration, "SELECT 1 / 0")?;
    let error = apply_package(attempt).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<sqlx::migrate::MigrateError>(),
        Some(sqlx::migrate::MigrateError::ExecuteMigration(_, 3))
    ));
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let created: Oid = sqlx::query_scalar("SELECT 'fixture_app.other'::regclass::oid")
        .fetch_one(&mut observer)
        .await?;

    fs::write(migration, "SELECT 1")?;
    apply_package(request(&project, root, &next, Some(&initial))?).await?;
    let mapped: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fixture_app.wamn_entity
         WHERE relation_oid=$1 AND package_id=$2 AND entity_id='other')",
    )
    .bind(created)
    .bind(next.package.id.as_str())
    .fetch_one(&mut observer)
    .await?;
    assert!(mapped);
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let name = publication(&mut observer).await?;
    let selection = PublicationSelection::from_manifests(owner.as_str(), &name, [&next]).await?;
    assert_eq!(
        selection.tables,
        wamn_package::package_schema::captured_tables(&next).collect::<Vec<_>>()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn retry_captures_model_after_failed_first_install() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let next = release("1.0.0")?;
    let attempt = request(&project, root, &next, None)?;
    let migration = root.join("migrations/0002_fail.sql");
    fs::write(&migration, "SELECT 1 / 0")?;
    let error = apply_package(attempt).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<sqlx::migrate::MigrateError>(),
        Some(sqlx::migrate::MigrateError::ExecuteMigration(_, 2))
    ));
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let created: Oid = sqlx::query_scalar("SELECT 'fixture_app.item'::regclass::oid")
        .fetch_one(&mut observer)
        .await?;

    fs::write(migration, "SELECT 1")?;
    apply_package(request(&project, root, &next, None)?).await?;
    let mapped: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM fixture_app.wamn_entity
         WHERE relation_oid=$1 AND package_id=$2 AND entity_id='item')",
    )
    .bind(created)
    .bind(next.package.id.as_str())
    .fetch_one(&mut observer)
    .await?;
    assert!(mapped);
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let name = publication(&mut observer).await?;
    let selection = PublicationSelection::from_manifests(owner.as_str(), &name, [&next]).await?;
    assert_eq!(
        selection.tables,
        wamn_package::package_schema::captured_tables(&next).collect::<Vec<_>>()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn surviving_captured_table_can_return_as_captured() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let initial = release("1.0.0")?;
    apply_package(request(&project, root, &initial, None)?).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let original: Oid = sqlx::query_scalar("SELECT 'fixture_app.item'::regclass::oid")
        .fetch_one(&mut observer)
        .await?;
    let mut removed = release("2.0.0")?;
    removed.models.clear();
    apply_package(request(&project, root, &removed, Some(&initial))?).await?;

    let next = release("3.0.0")?;
    apply_package(request(&project, root, &next, Some(&removed))?).await?;
    let restored: Oid = sqlx::query_scalar("SELECT 'fixture_app.item'::regclass::oid")
        .fetch_one(&mut observer)
        .await?;
    assert_eq!(restored, original);
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let name = publication(&mut observer).await?;
    let selection = PublicationSelection::from_manifests(owner.as_str(), &name, [&next]).await?;
    assert_eq!(
        selection.tables,
        wamn_package::package_schema::captured_tables(&next).collect::<Vec<_>>()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn renamed_excluded_table_cannot_return_as_captured() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let mut initial = release("1.0.0")?;
    initial.models.get_mut("item").unwrap().cdc = Some(CdcDisposition::Excluded);
    apply_package(request(&project, root, &initial, None)?).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let original: Oid = sqlx::query_scalar("SELECT 'fixture_app.item'::regclass::oid")
        .fetch_one(&mut observer)
        .await?;
    let mut removed = release("2.0.0")?;
    removed.models.clear();
    apply_package(request(&project, root, &removed, Some(&initial))?).await?;
    let digest = || {
        sqlx::query_scalar::<_, String>(
            "SELECT artifact_digest FROM catalog.package WHERE package_id=$1",
        )
        .bind(removed.package.id.as_str())
    };
    let installed = digest().fetch_one(&mut observer).await?;

    let mut next = release("3.0.0")?;
    next.models.get_mut("item").unwrap().table = "renamed".parse()?;
    fs::write(
        root.join("migrations/0002_rename.sql"),
        "ALTER TABLE fixture_app.item RENAME TO renamed",
    )?;
    let error = apply_package(request(&project, root, &next, Some(&removed))?)
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<CaptureChange>().is_some());
    assert_eq!(digest().fetch_one(&mut observer).await?, installed);
    let renamed: Oid = sqlx::query_scalar("SELECT 'fixture_app.renamed'::regclass::oid")
        .fetch_one(&mut observer)
        .await?;
    assert_eq!(renamed, original);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn excluded_table_cannot_return_as_captured_in_another_schema() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let mut initial = release("1.0.0")?;
    initial.models.get_mut("item").unwrap().cdc = Some(CdcDisposition::Excluded);
    apply_package(request(&project, root, &initial, None)?).await?;
    let mut removed = release("2.0.0")?;
    removed.models.clear();
    apply_package(request(&project, root, &removed, Some(&initial))?).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let digest = || {
        sqlx::query_scalar::<_, String>(
            "SELECT artifact_digest FROM catalog.package WHERE package_id=$1",
        )
        .bind(removed.package.id.as_str())
    };
    let installed = digest().fetch_one(&mut observer).await?;

    let mut next = release("3.0.0")?;
    next.models.get_mut("item").unwrap().schema = "fixture_other".parse()?;
    fs::write(
        root.join("migrations/0002_move.sql"),
        "ALTER TABLE fixture_app.item SET SCHEMA fixture_other",
    )?;
    let result = apply_package(request(&project, root, &next, Some(&removed))?).await;
    let error = result.unwrap_err();
    assert!(
        error
            .downcast::<crate::apply_package::entity_maps::SchemaMove>()
            .is_ok()
    );
    assert_eq!(digest().fetch_one(&mut observer).await?, installed);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn moved_excluded_table_cannot_be_captured_under_a_new_model_id() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let mut initial = release("1.0.0")?;
    initial.models.get_mut("item").unwrap().cdc = Some(CdcDisposition::Excluded);
    apply_package(request(&project, root, &initial, None)?).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let original: Oid = sqlx::query_scalar("SELECT 'fixture_app.item'::regclass::oid")
        .fetch_one(&mut observer)
        .await?;
    let digest = || {
        sqlx::query_scalar::<_, String>(
            "SELECT artifact_digest FROM catalog.package WHERE package_id=$1",
        )
        .bind(initial.package.id.as_str())
    };
    let installed = digest().fetch_one(&mut observer).await?;

    let mut next = release("2.0.0")?;
    let mut model = next.models.remove("item").unwrap();
    model.schema = "fixture_other".parse()?;
    next.models.insert("replacement".parse()?, model);
    fs::write(
        root.join("migrations/0002_move.sql"),
        "ALTER TABLE fixture_app.item SET SCHEMA fixture_other",
    )?;
    let error = apply_package(request(&project, root, &next, Some(&initial))?)
        .await
        .unwrap_err();
    error.downcast::<crate::apply_package::entity_maps::SchemaMove>()?;
    assert_eq!(digest().fetch_one(&mut observer).await?, installed);
    let moved: Oid = sqlx::query_scalar("SELECT 'fixture_other.item'::regclass::oid")
        .fetch_one(&mut observer)
        .await?;
    assert_eq!(moved, original);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn removed_captured_model_cannot_move_schemas_in_the_same_release() -> Result<()> {
    use postgres_protocol::escape::escape_identifier;

    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let initial = release("1.0.0")?;
    apply_package(request(&project, root, &initial, None)?).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let name = publication(&mut observer).await?;
    let mut admin = project.admin().await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "ALTER PUBLICATION {} SET TABLE ONLY fixture_app.item",
        escape_identifier(&name)
    )))
    .execute(&mut admin)
    .await?;
    let digest = || {
        sqlx::query_scalar::<_, String>(
            "SELECT artifact_digest FROM catalog.package WHERE package_id=$1",
        )
        .bind(initial.package.id.as_str())
    };
    let installed = digest().fetch_one(&mut observer).await?;

    let mut next = release("2.0.0")?;
    // Give the release a destination schema without declaring the moved table.
    let mut other = next.models.remove("item").unwrap();
    other.schema = "fixture_other".parse()?;
    other.table = "other".parse()?;
    next.models.insert(other.table.clone(), other);
    fs::write(
        root.join("migrations/0002_move.sql"),
        "CREATE TABLE fixture_other.other(id int PRIMARY KEY);
         ALTER TABLE fixture_app.item SET SCHEMA fixture_other",
    )?;
    let error = apply_package(request(&project, root, &next, Some(&initial))?)
        .await
        .unwrap_err();
    // The refusal must identify the schema move.
    error.downcast::<crate::apply_package::entity_maps::SchemaMove>()?;
    assert_eq!(digest().fetch_one(&mut observer).await?, installed);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn another_package_cannot_move_and_capture_an_excluded_table() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let source_root = scratch.path().join("source");
    let mut source = release("1.0.0")?;
    source.package.id = "source".parse()?;
    let mut excluded = source.models.remove("item").unwrap();
    excluded.owner = source.package.id.clone();
    excluded.schema = "source_app".parse()?;
    excluded.table = "private_item".parse()?;
    excluded.cdc = Some(CdcDisposition::Excluded);
    source.models.insert(excluded.table.clone(), excluded);
    let install = request(&project, &source_root, &source, None)?;
    fs::write(
        source_root.join("migrations/0001_create.sql"),
        "CREATE TABLE source_app.private_item(id int PRIMARY KEY)",
    )?;
    apply_package(install).await?;

    let root = scratch.path().join("fixture");
    let initial = release("1.0.0")?;
    apply_package(request(&project, &root, &initial, None)?).await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let digest = || {
        sqlx::query_scalar::<_, String>(
            "SELECT artifact_digest FROM catalog.package WHERE package_id=$1",
        )
        .bind(initial.package.id.as_str())
    };
    let installed = digest().fetch_one(&mut observer).await?;

    let mut next = release("2.0.0")?;
    let mut captured = next.models["item"].clone();
    captured.table = "private_item".parse()?;
    next.models.insert(captured.table.clone(), captured);
    fs::write(
        root.join("migrations/0002_move.sql"),
        "ALTER TABLE source_app.private_item SET SCHEMA fixture_app",
    )?;
    let error = apply_package(request(&project, &root, &next, Some(&initial))?)
        .await
        .unwrap_err();
    // The move must be refused even though the exclusion belongs to another package.
    error.downcast::<crate::apply_package::entity_maps::SchemaMove>()?;
    assert_eq!(digest().fetch_one(&mut observer).await?, installed);
    Ok(())
}
