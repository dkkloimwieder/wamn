//! Run the change capture process.

pub mod readiness;
pub mod replication;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tokio_util::sync::CancellationToken;
use wamn_event::reader::{EventPublisher, ReaderConfig, SessionFate, drain};
use wamn_kubernetes::capture_state::CaptureState;

use crate::{readiness::SessionReadiness, replication::ReplicationSource};

const CAPTURE_GAP_EVENT: &str = "CDC_CAPTURE_GAP";

/// Run one replication session until shutdown or failure.
///
/// # Errors
///
/// Return the first failure from opening or draining the session so Kubernetes
/// can restart the pod. A publish order gap holds the pod unready for recovery.
pub async fn run(
    source: &Arc<ReplicationSource>,
    config: &ReaderConfig,
    publisher: &impl EventPublisher,
    token: &CancellationToken,
    session_open: &AtomicBool,
    state: &CaptureState,
) -> anyhow::Result<()> {
    let monitor = token.child_token();
    source.start_monitor(monitor.clone());
    let _monitor_shutdown = monitor.drop_guard();
    if token.is_cancelled() {
        return Ok(());
    }

    let is_stopping = || token.is_cancelled();
    let wait_to_retry = async |delay| {
        tokio::select! {
            () = token.cancelled() => true,
            () = tokio::time::sleep(delay) => false,
        }
    };

    if state.snapshot().await?.is_stopped(source.name())? {
        wait_for_recovery(source.name(), token).await;
        return Ok(());
    }

    // The shutdown signal stops new sends. Keep the WAL connection open
    // until the drain can read the current Commit and flush confirmed progress.
    let opened = tokio::select! {
        biased;
        () = token.cancelled() => return Ok(()),
        result = source.open(CancellationToken::new()) => result,
    };
    let mut session = match opened {
        Ok(session) => session,
        Err(error) => match error.fate {
            SessionFate::Cancelled => return Ok(()),
            SessionFate::CaptureGap => return Err(capture_failure(source.name(), error.source)),
            SessionFate::Fatal | SessionFate::Reopen => {
                return Err(error.source.context("open session"));
            }
        },
    };
    // A prior session can record a stop between the first read and acquisition.
    let snapshot = state.snapshot().await?;
    if snapshot.is_stopped(source.name())? {
        session.shutdown().await;
        drop(session);
        wait_for_recovery(source.name(), token).await;
        return Ok(());
    }
    let readiness = SessionReadiness::open(session_open);
    tracing::info!("walsender session open; draining");

    let outcome = drain(
        &mut session,
        config,
        publisher,
        &is_stopping,
        &wait_to_retry,
        token.cancelled(),
    )
    .await;
    // Record the caller's cancellation before closing the session.
    let cancellation_requested = token.is_cancelled();
    drop(readiness);
    let result = match outcome.result {
        Err(error) if error.is_publish_order_gap() => {
            let _ = capture_failure(source.name(), error.source);
            let mut persist_stop = std::pin::pin!(async {
                while let Err(error) = state.stop(&snapshot, source.name()).await {
                    tracing::error!(%error, "persist CDC publish order stop");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            });
            // Answer PostgreSQL keepalives until another reader can see the stop.
            tokio::select! {
                biased;
                () = &mut persist_stop => {}
                () = session.hold_position() => {
                    tracing::error!("replication ended before the CDC publish order stop was saved");
                    persist_stop.await;
                }
            }
            session.shutdown().await;
            drop(session);
            token.cancelled().await;
            return Ok(());
        }
        result => result,
    };
    session.shutdown().await;
    match result {
        Ok(()) => {
            tracing::info!(commits = outcome.commits, "CDC reader shutdown");
            Ok(())
        }
        Err(error) => match error.fate {
            SessionFate::Reopen => Err(error.source.context("drain")),
            _ if cancellation_requested => Ok(()),
            SessionFate::Cancelled => Ok(()),
            SessionFate::CaptureGap => Err(capture_failure(source.name(), error.source)),
            SessionFate::Fatal => Err(error.source.context("drain")),
        },
    }
}

async fn wait_for_recovery(name: &str, token: &CancellationToken) {
    let _ = capture_failure(name, anyhow::anyhow!("previous CDC publish order stop"));
    token.cancelled().await;
}

fn capture_failure(name: &str, error: anyhow::Error) -> anyhow::Error {
    tracing::error!(target: "wamn::event_reader", event = CAPTURE_GAP_EVENT, "slot" = name,
        %error, "Capture stopped. Follow CDC capture gap recovery.");
    error.context("CDC capture gap")
}
