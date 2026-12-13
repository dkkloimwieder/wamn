//! Repair lost capture positions and record operator resynchronization.
//! Recovery keeps the reader stopped. Control restarts it after closing the gap.

use crate::env::database::{CaptureStatus, PendingCaptureGap};
use crate::env_sql_effects;
use crate::registry::lifecycle_lock::LifecycleLock;

use anyhow::Context as _;
use chrono::{DateTime, Utc};

use wamn_registry::name::validate_project_env_cdc;
use wamn_registry::{
    Triple,
    name::{cdc_object_name, project_env_database_name},
};

/// The gap row `recover-capture-gap` wrote.
#[derive(Debug)]
pub struct RecoveredCaptureGap {
    pub triple: Triple,
    pub replication_name: String,
    pub reason: String,
    pub start_lsn: Option<String>,
    pub start_at: DateTime<Utc>,
    pub end_lsn: String,
    pub created_at: DateTime<Utc>,
}

/// The gap row `close-capture-gap` closed.
#[derive(Debug)]
pub struct ClosedCaptureGap {
    pub triple: Triple,
    pub replication_name: String,
    pub created_at: DateTime<Utc>,
    pub resync_at: DateTime<Utc>,
}

/// Record the gap before recreating the capture position under its original name.
pub(super) async fn recover_capture_gap(
    triple: &Triple,
    instance: &wamn_registry::instance_suffix::InstanceSuffix,
    admin_database_url: &str,
    platform: &super::super::Platform,
    system: &LifecycleLock,
) -> anyhow::Result<RecoveredCaptureGap> {
    validate_project_env_cdc(&triple.org, &triple.project, &triple.env)
        .map_err(|e| anyhow::anyhow!("cdc names: {e}"))?;
    let replication_name = cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
    let database = project_env_database_name(&triple.org, &triple.project, &triple.env, instance);

    let registered_at = env_sql_effects::capture_registration(system, triple)
        .await?
        .with_context(|| format!("{triple} has no CDC reader registration"))?;
    let pending = env_sql_effects::pending_capture_gap(system, triple).await?;
    let (preflight, mut project) = env_sql_effects::inspect_capture(
        admin_database_url,
        &database,
        &replication_name,
        pending.clone(),
    )
    .await?;
    anyhow::ensure!(
        crate::capture_sql::publication_exists(&mut project, &replication_name).await?,
        "{triple} has no CDC publication to recover"
    );
    drop(project);
    anyhow::ensure!(
        !matches!(preflight, CaptureStatus::Healthy),
        "slot {replication_name} is healthy: {triple} has no capture gap"
    );

    super::set_paused(platform, system, triple, instance, true).await?;
    platform.cluster.wait_reader_stopped(triple).await?;

    let (status, mut admin) =
        env_sql_effects::inspect_capture(admin_database_url, &database, &replication_name, pending)
            .await?;
    let (gap, repaired_position) = match status {
        CaptureStatus::Healthy => {
            super::set_paused(platform, system, triple, instance, false).await?;
            anyhow::bail!("slot {replication_name} is healthy after the reader stopped");
        }
        CaptureStatus::PendingGap {
            gap,
            repaired_position,
        } => (gap, repaired_position),
        CaptureStatus::NewGap { reason, confirmed } => {
            let start_lsn = confirmed;
            let start_at = registered_at;
            let created_at = env_sql_effects::record_capture_gap(
                system,
                triple,
                &replication_name,
                &reason,
                start_lsn.as_deref(),
                start_at,
            )
            .await?;
            (
                PendingCaptureGap {
                    created_at,
                    reason,
                    start_lsn,
                    start_at,
                },
                None,
            )
        }
    };

    let end_lsn = match repaired_position {
        Some(end_lsn) => end_lsn,
        None => env_sql_effects::repair_capture(&mut admin, &replication_name).await?,
    };
    env_sql_effects::finish_capture_gap(system, triple, gap.created_at, &end_lsn).await?;

    Ok(RecoveredCaptureGap {
        triple: triple.clone(),
        replication_name,
        reason: gap.reason,
        start_lsn: gap.start_lsn,
        start_at: gap.start_at,
        end_lsn,
        created_at: gap.created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wamn_test_infrastructure::{containers::start_postgres, database::database_admin_url};

    #[tokio::test]
    #[ignore = "requires: docker"]
    async fn repair_keeps_the_recorded_start_on_retry() -> anyhow::Result<()> {
        let postgres = start_postgres().await?;
        let database = "postgres";
        let url = database_admin_url(&postgres, database)?;
        let name = "capture";
        let mut admin = wamn_postgres::connect(url.as_str()).await?;
        let original = env_sql_effects::repair_capture(&mut admin, name).await?;
        let (status, _) =
            env_sql_effects::inspect_capture(url.as_str(), database, name, None).await?;
        assert!(matches!(status, CaptureStatus::Healthy));
        let gap = || PendingCaptureGap {
            reason: "wal_removed".into(),
            start_lsn: Some(original.clone()),
            created_at: Utc::now(),
            start_at: Utc::now(),
        };
        // Write WAL so the replacement starts after the original position.
        sqlx::query("CREATE TABLE recovery_test (id integer)")
            .execute(&mut admin)
            .await?;
        let replacement = env_sql_effects::repair_capture(&mut admin, name).await?;
        let (status, _) =
            env_sql_effects::inspect_capture(url.as_str(), database, name, Some(gap())).await?;
        let CaptureStatus::PendingGap {
            gap,
            repaired_position,
        } = status
        else {
            panic!("recovery must continue the recorded gap");
        };
        assert_eq!(gap.start_lsn.as_deref(), Some(original.as_str()));
        assert_eq!(repaired_position.as_deref(), Some(replacement.as_str()));
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker"]
    async fn missing_slot_has_no_confirmed_position() -> anyhow::Result<()> {
        let postgres = start_postgres().await?;
        let database = "postgres";
        let url = database_admin_url(&postgres, database)?;
        let (status, _) =
            env_sql_effects::inspect_capture(url.as_str(), database, "capture", None).await?;
        let CaptureStatus::NewGap { reason, confirmed } = status else {
            panic!("a missing slot requires a new gap");
        };
        assert_eq!(reason, crate::env::database::MISSING_CAPTURE_REASON);
        assert!(confirmed.is_none());
        Ok(())
    }
}
