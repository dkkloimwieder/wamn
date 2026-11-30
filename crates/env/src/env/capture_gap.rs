//! Stop capture for recovery and retry reader restart after resynchronization.
use super::Platform;
use crate::env_sql_effects;
use crate::registry::lifecycle_lock::LifecycleLock;
use anyhow::{Context as _, ensure};
pub use recovery::{ClosedCaptureGap, RecoveredCaptureGap};
use serde_json::json;
use wamn_registry::Triple;

mod recovery;

async fn set_paused(platform: &Platform, triple: &Triple, paused: bool) -> anyhow::Result<()> {
    let name =
        wamn_registry::name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    super::release::update_project(
        &platform.cluster,
        &platform.chart,
        &name,
        json!({"cdcReader":{"pause":paused}}),
    )
    .await?;
    if !paused && platform.cluster.reader_exists(triple).await? {
        platform.cluster.wait_reader_ready(triple).await?;
    }
    Ok(())
}

/// Recover a lost capture position while pausing its reader through the project chart.
pub(super) async fn recover(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<RecoveredCaptureGap> {
    let instance = env_sql_effects::capture_instance(system, triple).await?;
    let owner =
        wamn_postgres::database::connection_for(triple, &instance, &platform.cluster.namespace);
    let publication_exists = platform
        .cluster
        .publication_exists(&owner.database)
        .await
        .with_context(|| format!("read CDC Publication for {triple}"))?;
    ensure!(
        publication_exists,
        "{triple} has no CDC Publication to recover"
    );
    let capture = wamn_postgres::database::capture_configuration(owner)?;
    platform.prepare_database(&capture).await?;
    recovery::recover_capture_gap(triple, &instance, &capture.to_json()?, platform, system).await
}

/// Record resynchronization and retry restarting the reader without changing its time.
pub(super) async fn close(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<ClosedCaptureGap> {
    let closed = env_sql_effects::close_capture_gap(system, triple).await?;
    let paused = env_sql_effects::capture_gap_open(system, triple).await?;
    set_paused(platform, triple, paused).await?;
    Ok(closed)
}
