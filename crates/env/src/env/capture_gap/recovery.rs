//! Repair lost capture positions and record operator resynchronization.
//! Recovery keeps the reader stopped. Control restarts it after closing the gap.

use crate::env::database::{
    CaptureStatus, MISSING_CAPTURE_REASON, PUBLISH_ORDER_CAPTURE_REASON, PendingCaptureGap,
};
use crate::env_sql_effects;
use crate::registry::lifecycle_lock::LifecycleLock;

use chrono::{DateTime, Utc};

use wamn_kubernetes::capture_state::CaptureState;
use wamn_registry::name::{cdc_reader_name, validate_project_env_cdc};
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

    let registered_at = env_sql_effects::capture_registration(system, triple).await?;
    let pending = env_sql_effects::pending_capture_gap(system, triple).await?;
    let state = CaptureState::new(
        &platform.cluster.client,
        &cdc_reader_name(&triple.org, &triple.project, &triple.env),
    );
    let initial = state.snapshot().await?;
    // Preflight refuses an active or healthy slot before scaling the reader down.
    let (preflight, _) = env_sql_effects::inspect_capture(
        admin_database_url,
        &database,
        &replication_name,
        pending.clone(),
        initial.is_stopped(&replication_name)?,
    )
    .await?;
    anyhow::ensure!(
        !matches!(preflight, CaptureStatus::Healthy),
        "slot {replication_name} is healthy: {triple} has no capture gap"
    );

    super::set_paused(platform, system, triple, instance, true).await?;
    platform.cluster.wait_reader_stopped(triple).await?;

    let stopped = state.snapshot().await?;
    let publish_stopped = stopped.is_stopped(&replication_name)?;
    let (status, mut admin) = env_sql_effects::inspect_capture(
        admin_database_url,
        &database,
        &replication_name,
        pending,
        publish_stopped,
    )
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
            let last = if publish_stopped || reason == PUBLISH_ORDER_CAPTURE_REASON {
                None
            } else {
                let credentials = super::super::broker::job_user(
                    platform,
                    &triple.org,
                    &triple.env,
                    wamn_identity_protocol::nats::UserPurpose::Recovery {
                        project: triple.project.clone(),
                    },
                )
                .await?;
                let stream =
                    wamn_registry::name::stream_name(&triple.org, &triple.project, &triple.env);
                wamn_broker::deployment::last_capture_event(
                    &platform.nats_url,
                    &credentials,
                    &stream,
                    triple,
                )
                .await?
            };
            let start_lsn = if reason == MISSING_CAPTURE_REASON {
                last.map(|(lsn, _)| format!("{:X}/{:X}", lsn >> 32, lsn & 0xFFFF_FFFF))
            } else {
                confirmed
            };
            let start_at = last.map_or(registered_at, |(_, at)| at);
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
    state.clear(&stopped).await?;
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
    async fn publish_order_recovery_preserves_the_original_confirmed_position() -> anyhow::Result<()>
    {
        let postgres = start_postgres().await?;
        let database = "postgres";
        let url = database_admin_url(&postgres, database)?;
        let name = "capture";
        let mut admin = wamn_postgres::connect(url.as_str()).await?;
        let original = env_sql_effects::repair_capture(&mut admin, name).await?;
        let (untracked, _) =
            env_sql_effects::inspect_capture(url.as_str(), database, name, None, false).await?;
        assert!(matches!(untracked, CaptureStatus::Healthy));
        let (status, _) =
            env_sql_effects::inspect_capture(url.as_str(), database, name, None, true).await?;
        let CaptureStatus::NewGap { reason, confirmed } = status else {
            panic!("a stopped reader requires a new gap");
        };
        assert_eq!(confirmed.as_deref(), Some(original.as_str()));
        let gap = || PendingCaptureGap {
            reason: reason.clone(),
            start_lsn: Some(original.clone()),
            created_at: Utc::now(),
            start_at: Utc::now(),
        };
        let (status, _) =
            env_sql_effects::inspect_capture(url.as_str(), database, name, Some(gap()), true)
                .await?;
        assert!(matches!(
            status,
            CaptureStatus::PendingGap {
                repaired_position: None,
                ..
            }
        ));
        // Write WAL so the replacement starts after the original position.
        sqlx::query("CREATE TABLE recovery_test (id integer)")
            .execute(&mut admin)
            .await?;
        let replacement = env_sql_effects::repair_capture(&mut admin, name).await?;
        let (status, _) =
            env_sql_effects::inspect_capture(url.as_str(), database, name, Some(gap()), true)
                .await?;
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
    async fn missing_slot_with_disputed_order_has_no_trusted_position() -> anyhow::Result<()> {
        let postgres = start_postgres().await?;
        let database = "postgres";
        let url = database_admin_url(&postgres, database)?;
        let (status, _) =
            env_sql_effects::inspect_capture(url.as_str(), database, "capture", None, true).await?;
        let CaptureStatus::NewGap { reason, confirmed } = status else {
            panic!("a missing slot requires a new gap");
        };
        assert_eq!(reason, PUBLISH_ORDER_CAPTURE_REASON);
        assert!(confirmed.is_none());
        Ok(())
    }
}
