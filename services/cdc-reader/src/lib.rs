//! Start and reopen sessions for the change capture process.

pub mod replication;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::bail;
use tokio_util::sync::CancellationToken;
use wamn_broker::publisher::JetStreamPublisher;
use wamn_event::reader::{ReaderConfig, SessionFate, drain};

use crate::replication::ReplicationSource;

const CAPTURE_GAP_EVENT: &str = "CDC_CAPTURE_GAP";
const MAX_CONSECUTIVE_FAILURES: u32 = 10;
const REOPEN_RATE_WINDOW: Duration = Duration::from_secs(60);
const REOPEN_RATE_CAP: usize = 20;
const BASE_REOPEN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_REOPEN_BACKOFF: Duration = Duration::from_secs(30);

/// The reader applies the same retry rules after an open or drain failure.
///
/// A committed transaction resets the consecutive failure count. The reader
/// stops when that count reaches `MAX_CONSECUTIVE_FAILURES`. It also stops when
/// the number of reopens in `REOPEN_RATE_WINDOW` exceeds `REOPEN_RATE_CAP`.
struct ReopenLadder {
    /// Consecutive re-opens with no committed transaction between them.
    consecutive_failures: u32,
    /// Every re-open ever taken (the `reopens` gauge — E2).
    total_reopens: u64,
    /// Re-open instants inside the trailing window, oldest first.
    window_reopens: VecDeque<Instant>,
}

/// The ladder's verdict for one re-open.
enum LadderStep {
    /// Sleep this long, then re-open.
    Backoff(Duration),
    /// The cap tripped — terminate the reader with this reason.
    Trip(String),
}

impl ReopenLadder {
    fn new() -> Self {
        Self {
            consecutive_failures: 0,
            total_reopens: 0,
            window_reopens: VecDeque::new(),
        }
    }

    fn reopens(&self) -> u64 {
        self.total_reopens
    }

    fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// Record a re-open of a session that produced `commits` committed
    /// transactions, and return the next step: a bounded backoff, or a trip
    /// that must terminate the reader.
    fn note_reopen(&mut self, now: Instant, commits: u64) -> LadderStep {
        self.total_reopens += 1;
        if commits > 0 {
            self.consecutive_failures = 0;
        } else {
            self.consecutive_failures += 1;
        }
        self.window_reopens.push_back(now);
        while let Some(&front) = self.window_reopens.front() {
            if now.saturating_duration_since(front) > REOPEN_RATE_WINDOW {
                self.window_reopens.pop_front();
            } else {
                break;
            }
        }
        if self.consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
            return LadderStep::Trip(format!(
                "{} consecutive re-opens with no committed transaction between them",
                self.consecutive_failures
            ));
        }
        if self.window_reopens.len() > REOPEN_RATE_CAP {
            return LadderStep::Trip(format!(
                "{} re-opens within {:?} — a sustained flap",
                self.window_reopens.len(),
                REOPEN_RATE_WINDOW
            ));
        }
        // The delay grows with consecutive failures up to MAX_REOPEN_BACKOFF.
        let shift = self.consecutive_failures.saturating_sub(1).min(20);
        let backoff = BASE_REOPEN_BACKOFF
            .saturating_mul(1u32 << shift)
            .min(MAX_REOPEN_BACKOFF);
        LadderStep::Backoff(backoff)
    }
}

/// Run the reader and reopen transiently severed sessions on a bounded backoff.
pub async fn run(
    source: &Arc<ReplicationSource>,
    config: &ReaderConfig,
    publisher: &JetStreamPublisher,
    token: &CancellationToken,
) -> anyhow::Result<()> {
    let monitor = token.child_token();
    source.start_monitor(monitor.clone());
    let _monitor_shutdown = monitor.drop_guard();
    let is_stopping = || token.is_cancelled();
    let wait_to_retry = async |delay| {
        tokio::select! {
            () = token.cancelled() => true,
            () = tokio::time::sleep(delay) => false,
        }
    };

    let mut ladder = ReopenLadder::new();
    loop {
        if token.is_cancelled() {
            return Ok(());
        }
        let mut session = match source.open(token.child_token()).await {
            Ok(session) => session,
            Err(error) => match error.fate {
                SessionFate::Cancelled => return Ok(()),
                SessionFate::CaptureGap => {
                    return Err(capture_failure(source.name(), error.source));
                }
                SessionFate::Fatal => return Err(error.source.context("open session")),
                SessionFate::Reopen => {
                    ladder_step_or_bail(&mut ladder, 0, &error.source, token).await?;
                    continue;
                }
            },
        };
        tracing::info!(
            reopens = ladder.reopens(),
            "walsender session open; draining"
        );

        let outcome = drain(
            &mut session,
            config,
            publisher,
            &is_stopping,
            &wait_to_retry,
        )
        .await;
        // Shutting down a session cancels its own token. Check caller intent first.
        let cancellation_requested = token.is_cancelled();
        session.shutdown().await;
        match outcome.result {
            Ok(()) => {
                tracing::info!(
                    reopens = ladder.reopens(),
                    commits = outcome.commits,
                    "shutdown requested; exiting cleanly"
                );
                return Ok(());
            }
            Err(_) if cancellation_requested => return Ok(()),
            Err(error) => match error.fate {
                SessionFate::Cancelled => return Ok(()),
                SessionFate::CaptureGap => {
                    return Err(capture_failure(source.name(), error.source));
                }
                SessionFate::Fatal => return Err(error.source.context("drain")),
                SessionFate::Reopen => {
                    ladder_step_or_bail(&mut ladder, outcome.commits, &error.source, token).await?;
                }
            },
        }
    }
}

fn capture_failure(name: &str, error: anyhow::Error) -> anyhow::Error {
    tracing::error!(target: "wamn::event_reader", event = CAPTURE_GAP_EVENT, "slot" = name,
        %error, "capture stopped; recover the slot and restart the reader");
    error.context("CDC capture gap")
}

/// Feed one re-open into the shared ladder and act on its verdict: bail if the
/// cap tripped (R11 — nonzero exit), else back off the returned interval
/// (interruptible by shutdown) before the loop re-opens.
async fn ladder_step_or_bail(
    ladder: &mut ReopenLadder,
    commits: u64,
    e: &anyhow::Error,
    token: &CancellationToken,
) -> anyhow::Result<()> {
    match ladder.note_reopen(Instant::now(), commits) {
        LadderStep::Trip(reason) => {
            bail!("reader reopen cap tripped ({reason}); last error: {e}")
        }
        LadderStep::Backoff(delay) => {
            tracing::warn!(
                error = %e,
                reopens = ladder.reopens(),
                consecutive_failures = ladder.consecutive_failures(),
                backoff_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                "session severed/failed; backing off before re-open"
            );
            tokio::select! {
                () = token.cancelled() => {}
                () = tokio::time::sleep(delay) => {}
            }
            Ok(())
        }
    }
}
