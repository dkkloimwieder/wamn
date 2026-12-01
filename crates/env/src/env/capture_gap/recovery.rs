//! Repair lost capture positions and record operator resynchronization.
//! Recovery keeps the reader stopped. Control restarts it after closing the gap.

use crate::env::database::{CaptureStatus, MISSING_CAPTURE_REASON, PendingCaptureGap};
use crate::env_sql_effects;
use crate::registry::lifecycle_lock::LifecycleLock;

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

    let registered_at = env_sql_effects::capture_registration(system, triple).await?;
    let pending = env_sql_effects::pending_capture_gap(system, triple).await?;
    let (status, mut admin) = env_sql_effects::inspect_capture(
        admin_database_url,
        &database,
        &replication_name,
        triple,
        pending,
    )
    .await?;
    let (gap, repaired_position) = match status {
        CaptureStatus::PendingGap {
            gap,
            repaired_position,
        } => (gap, repaired_position),
        CaptureStatus::NewGap { reason, confirmed } => {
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
            let last = wamn_broker::deployment::last_capture_event(
                &platform.nats_url,
                &credentials,
                &stream,
                triple,
            )
            .await?;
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

    // Stop the reader before repair can provide a new position.
    super::set_paused(platform, system, triple, instance, true).await?;
    platform.cluster.wait_reader_stopped(triple).await?;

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
