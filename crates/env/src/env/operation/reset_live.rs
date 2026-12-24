//! Checks that a reset makes before it stops the project.

use super::{
    DatabaseConnection, DeployPackages, LifecycleLock, apply_package,
    capture_recovery_live::{release, request},
    reset_packages,
};
use anyhow::Result;
use serde_json::{Value, json};
use sqlx::Connection as _;
use wamn_digest::bytes_sha256;
use wamn_registry::Triple;
use wamn_test_infrastructure::{
    database,
    publish::{Server, fixture_registry},
};

/// Write the handler role with the given state.
async fn set_role(project: &database::Project, active: bool) -> Result<()> {
    let mut admin = project.admin().await?;
    let mut tx = admin.begin().await?;
    wamn_postgres::bind_platform_principal(
        &mut tx,
        wamn_principal::PlatformComponent::Provisioning,
    )
    .await?;
    sqlx::query(
        "INSERT INTO platform.role (name, active) VALUES ('clerk', $1)
         ON CONFLICT (name) DO UPDATE SET active = EXCLUDED.active",
    )
    .bind(active)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn inactive_handler_role_refuses_reset_and_keeps_the_project() -> Result<()> {
    let project = database::project().await?;
    let scratch = tempfile::tempdir()?;
    let mut manifest = release("1.0.0")?;
    manifest.custom_operations = serde_json::from_value(json!({"events.track": {
        "type": "event_handler", "visibility": "private", "input": {"fields": []},
        "topics": ["fixture.wamn.cdc.item.*"], "role": "clerk"
    }}))?;
    manifest.deploy = Some(serde_json::from_value(json!({"routes": {}}))?);

    // Serve the published form of the package for each reset attempt.
    let document = serde_json::to_vec(&manifest)?;
    let migrations = vec![0; 1024];
    let layer = |media_type: &str, bytes: &[u8]| json!({"mediaType": media_type, "digest": bytes_sha256(bytes), "size": bytes.len()});
    let artifact = serde_json::to_vec(&json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "artifactType": "application/vnd.wamn.package.v3",
        "config": layer("application/vnd.oci.empty.v1+json", b"{}"),
        "layers": [
            layer("application/vnd.wamn.package.manifest.v3+json", &document),
            layer("application/vnd.wamn.package.v1.tar", &migrations),
        ],
        "annotations": {"wamn.package.id": "fixture", "wamn.package.version": "1.0.0"},
    }))?;
    let digest = bytes_sha256(&artifact);
    let attempt = [(200, artifact), (200, document), (200, migrations)];
    let server = Server::start([attempt.clone(), attempt].concat()).await;
    let settings: Value = fixture_registry(scratch.path(), &server);
    let registry = DeployPackages {
        registry_token_metadata: false,
        registry_auth_file: serde_json::from_value(settings["registry_auth_file"].clone())?,
        insecure_registry: true,
        oci_ca_paths: Vec::new(),
    };

    let mut install = request(&project, scratch.path(), &manifest, None)?;
    install.package.artifact_digest = Some(digest);
    let owner = install.database_url.clone();
    apply_package(install).await?;
    database::execute(
        &mut project.admin().await?,
        "INSERT INTO fixture_app.item VALUES (42)",
    )
    .await?;

    let triple = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
    let check = || {
        LifecycleLock::hold(
            DatabaseConnection::Direct(owner.as_ref()),
            &triple,
            async |lock| {
                reset_packages(
                    &registry,
                    settings["artifact_base"].as_str(),
                    lock,
                    &triple.env,
                )
                .await
            },
        )
    };
    set_role(&project, true).await?;
    assert!(check().await?.manifests.contains_key("fixture"));
    set_role(&project, false).await?;
    let refusal = check().await.err().expect("the role is inactive");
    assert!(refusal.to_string().contains("clerk"));

    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let installed: Option<String> =
        sqlx::query_scalar("SELECT artifact_digest FROM catalog.package WHERE package_id = $1")
            .bind(manifest.package.id.as_str())
            .fetch_one(&mut observer)
            .await?;
    assert_eq!(installed, Some(digest.to_string()));
    let rows: Vec<i32> = sqlx::query_scalar("SELECT id FROM fixture_app.item")
        .fetch_all(&mut observer)
        .await?;
    assert_eq!(rows, [42]);
    Ok(())
}
