//! Run the change capture process.

pub mod readiness;
pub mod replication;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tokio_util::sync::CancellationToken;
use wamn_broker::publisher::JetStreamPublisher;
use wamn_event::reader::{ReaderConfig, SessionFate, drain};

use crate::replication::ReplicationSource;

const CAPTURE_GAP_EVENT: &str = "CDC_CAPTURE_GAP";

/// Run one replication session until shutdown or failure.
///
/// # Errors
///
/// Return the first failure from opening or draining the session so Kubernetes
/// can restart the pod.
pub async fn run(
    source: &Arc<ReplicationSource>,
    config: &ReaderConfig,
    publisher: &JetStreamPublisher,
    token: &CancellationToken,
    session_open: &AtomicBool,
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

    let mut session = match source.open(token.child_token(), session_open).await {
        Ok(session) => session,
        Err(error) => match error.fate {
            SessionFate::Cancelled => return Ok(()),
            SessionFate::CaptureGap => {
                return Err(capture_failure(source.name(), error.source));
            }
            SessionFate::Fatal | SessionFate::Reopen => {
                return Err(error.source.context("open session"));
            }
        },
    };
    tracing::info!("walsender session open; draining");

    let outcome = drain(
        &mut session,
        config,
        publisher,
        &is_stopping,
        &wait_to_retry,
    )
    .await;
    // Record the caller's cancellation before closing the session.
    let cancellation_requested = token.is_cancelled();
    session.shutdown().await;
    match outcome.result {
        Ok(()) => {
            tracing::info!(
                commits = outcome.commits,
                "shutdown requested; exiting cleanly"
            );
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

fn capture_failure(name: &str, error: anyhow::Error) -> anyhow::Error {
    tracing::error!(target: "wamn::event_reader", event = CAPTURE_GAP_EVENT, "slot" = name,
        %error, "capture stopped; recover the slot and restart the reader");
    error.context("CDC capture gap")
}
