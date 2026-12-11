//! Run the change capture process.

pub mod readiness;
pub mod replication;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;
use wamn_broker::publisher::{CAPTURE_CHECK_TIMEOUT, JetStreamPublisher};
use wamn_event::reader::{
    EventPublisher as _, ReaderConfig, ReplayCheck, ReplicationInput, SessionFate, drain_checked,
};

use crate::{readiness::SessionReadiness, replication::ReplicationSource};

const CAPTURE_GAP_EVENT: &str = "CDC_CAPTURE_GAP";

/// Run one replication session until shutdown or failure.
///
/// # Errors
///
/// Return a connection or publishing failure to the process supervisor.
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
    let deadline = Instant::now() + CAPTURE_CHECK_TIMEOUT;
    let candidate = tokio::select! {
        biased;
        () = token.cancelled() => return Ok(()),
        candidate = timeout_at(deadline, publisher.writer_candidate(&config.target)) => {
            candidate.context("read the CDC writer candidate before the deadline")??
        },
    };
    let opened = tokio::select! {
        biased;
        () = token.cancelled() => return Ok(()),
        result = timeout_at(deadline, source.open(CancellationToken::new())) => {
            result.context("open the CDC replication session before the deadline")?
        },
    };
    let mut session = match opened {
        Ok(session) => session,
        Err(error) => {
            return match error.fate {
                SessionFate::Cancelled => Ok(()),
                SessionFate::CaptureGap => Err(capture_failure(source.name(), error.source)),
                SessionFate::Fatal | SessionFate::Reopen => {
                    Err(error.source.context("open session"))
                }
            };
        }
    };
    let _readiness = SessionReadiness(session_open);
    if candidate.has_gap() {
        token.cancelled().await;
        session.shutdown().await;
        return Ok(());
    }
    let disconnected = session.disconnected();
    let writer = tokio::select! {
        biased;
        () = token.cancelled() => {
            session.shutdown().await;
            return Ok(());
        }
        () = disconnected.cancelled() => anyhow::bail!("CDC replication connection ended during acquisition"),
        result = timeout_at(deadline, publisher.claim_writer(&config.target, candidate)) => {
            result.context("claim the CDC writer before the deadline")??
        },
    };
    let events = tokio::select! {
        biased;
        () = token.cancelled() => {
            session.shutdown().await;
            return Ok(());
        }
        () = disconnected.cancelled() => Err(anyhow::anyhow!("CDC replication connection ended during startup check")),
        result = timeout_at(deadline, writer.replay_prefix(
            &config.target, session.confirmed_position(), |position| session.origin(position),
        )) => result.context("CDC stored replay check expired").and_then(|result| result),
    };
    let outcome = match events {
        Ok(prefix) => {
            let check = ReplayCheck {
                writer_sequence: writer.writer_sequence(),
                prefix,
                deadline,
                verified: session_open,
            };
            let is_stopping = || token.is_cancelled();
            let wait = async |delay| {
                tokio::select! {
                    () = token.cancelled() => true,
                    () = tokio::time::sleep(delay) => false,
                }
            };
            let run = drain_checked(
                &mut session,
                config,
                &writer,
                &is_stopping,
                &wait,
                token.cancelled(),
                check,
            );
            tokio::select! {
                biased;
                () = disconnected.cancelled() => {
                    if token.is_cancelled() {
                        return Ok(());
                    }
                    if !session_open.load(Ordering::Relaxed) {
                        let error = anyhow::anyhow!("CDC replication connection ended during WAL verification");
                        wait_for_recovery(source.name(), &writer, error, token).await;
                        session.shutdown().await;
                        return Ok(());
                    }
                    anyhow::bail!("CDC replication connection ended");
                }
                outcome = run => outcome,
            }
        }
        Err(error) => {
            wait_for_recovery(source.name(), &writer, error, token).await;
            session.shutdown().await;
            return Ok(());
        }
    };
    session_open.store(false, Ordering::Relaxed);
    let result = match outcome.result {
        Ok(()) => {
            tracing::info!(commits = outcome.commits, "CDC reader shutdown");
            Ok(())
        }
        Err(error) => match error.fate {
            SessionFate::CaptureGap => {
                wait_for_recovery(source.name(), &writer, error.source, token).await;
                Ok(())
            }
            SessionFate::Cancelled => Ok(()),
            SessionFate::Reopen | SessionFate::Fatal => Err(error.source.context("drain")),
        },
    };
    session.shutdown().await;
    result
}

async fn wait_for_recovery(
    name: &str,
    writer: &JetStreamPublisher,
    cause: anyhow::Error,
    token: &CancellationToken,
) {
    let _ = capture_failure(name, cause);
    retry_gap_report(token, async || {
        let result = tokio::time::timeout(Duration::from_secs(10), writer.report_gap())
            .await
            .context("CDC capture gap report expired")
            .and_then(|result| result);
        match result {
            Ok(()) => return true,
            Err(error) => tracing::debug!(%error, "record CDC capture gap on the source stream"),
        }
        tokio::time::timeout(Duration::from_secs(10), writer.last_sequence())
            .await
            .is_ok_and(|result| result.is_err_and(|error| writer.is_revoked(&error)))
    })
    .await;
    token.cancelled().await;
}

// Each attempt ends on its own deadline. Keep trying while this reader owns
// the stream so that recovery can find the gap after a broker outage.
async fn retry_gap_report(token: &CancellationToken, attempt: impl AsyncFn() -> bool) {
    let mut warning = std::pin::pin!(tokio::time::sleep(Duration::from_secs(30)));
    let mut warned = false;
    let mut delay = Duration::from_secs(1);
    loop {
        let backoff = delay;
        let retry = async {
            if attempt().await {
                return true;
            }
            tokio::time::sleep(backoff).await;
            false
        };
        let mut retry = std::pin::pin!(retry);
        let complete = loop {
            tokio::select! {
                biased;
                () = token.cancelled() => return,
                () = &mut warning, if !warned => {
                    warned = true;
                    tracing::warn!("CDC reader still waits to record the capture gap after 30 seconds");
                }
                complete = &mut retry => break complete,
            }
        };
        if complete {
            return;
        }
        delay = (delay * 2).min(Duration::from_secs(10));
    }
}

fn capture_failure(name: &str, error: anyhow::Error) -> anyhow::Error {
    tracing::error!(target: "wamn::event_reader", event = CAPTURE_GAP_EVENT, "slot" = name,
        %error, "Capture stopped. Follow CDC capture gap recovery.");
    error.context("CDC capture gap")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn gap_reporting_survives_a_broker_outage_past_two_minutes() {
        let token = CancellationToken::new();
        let restored = Instant::now() + Duration::from_secs(150);
        timeout_at(
            restored + Duration::from_secs(10),
            retry_gap_report(&token, async || Instant::now() >= restored),
        )
        .await
        .unwrap();
        assert!(Instant::now() >= restored);
    }
}
