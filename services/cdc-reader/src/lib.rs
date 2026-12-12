//! Run the change capture process.

pub mod readiness;
pub mod replication;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;
use wamn_broker::publisher::{CAPTURE_CHECK_TIMEOUT, JetStreamPublisher};
use wamn_event::reader::{
    EventPublisher as _, ReaderConfig, ReplayCheck, ReplicationInput, SessionFate, drain_checked,
};

use crate::{readiness::SessionReadiness, replication::ReplicationSource};

const CAPTURE_GAP_EVENT: &str = "CDC_CAPTURE_GAP";

// Space out failed starts without waiting a full startup deadline.
const RETRY_DELAY: Duration = Duration::from_secs(10);

/// Reports span all startup stages until replay succeeds.
#[derive(Debug, Default)]
pub struct Reader {
    gap_reported: bool,
    last_failure: Option<StartFailure>,
    reopen_position: Option<u64>,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum StartFailure {
    Database,
    Broker,
    CaptureGap,
}

impl StartFailure {
    pub fn database(error: &anyhow::Error) -> Self {
        if error.is::<replication::MissingSlot>() {
            Self::CaptureGap
        } else {
            Self::Database
        }
    }
}

impl Reader {
    fn report(&mut self, failure: StartFailure) {
        if self.last_failure == Some(failure) {
            return;
        }
        self.last_failure = Some(failure);
        if failure == StartFailure::CaptureGap {
            if !self.gap_reported {
                tracing::error!(target: "wamn::event_reader", event = CAPTURE_GAP_EVENT,
                    "Capture stopped. Follow CDC capture gap recovery.");
                self.gap_reported = true;
            }
        } else {
            tracing::error!(target: "wamn::event_reader", event = "CDC_START_FAILED",
                cause = ?failure, "CDC reader will retry startup");
        }
    }

    /// Keep the reader live while a prerequisite for capture is unavailable.
    pub async fn retry_start<T>(
        &mut self,
        token: &CancellationToken,
        attempt: impl AsyncFn() -> Result<T, StartFailure>,
    ) -> Option<T> {
        loop {
            tokio::select! {
                biased;
                () = token.cancelled() => return None,
                result = attempt() => match result {
                    Ok(value) => return Some(value),
                    Err(failure) => self.report(failure),
                },
            }
            tokio::select! {
                () = token.cancelled() => return None,
                () = tokio::time::sleep(RETRY_DELAY) => {}
            }
        }
    }

    /// Run capture until shutdown or a fatal processing failure.
    ///
    /// # Errors
    ///
    /// Return a fatal processing failure to the process supervisor.
    pub async fn run(
        &mut self,
        source: &Arc<ReplicationSource>,
        config: &ReaderConfig,
        publisher: &JetStreamPublisher,
        token: &CancellationToken,
        session_open: &AtomicBool,
    ) -> anyhow::Result<()> {
        let monitor = token.child_token();
        source.start_monitor(monitor.clone());
        let _monitor_shutdown = monitor.drop_guard();
        loop {
            let start = self
                .retry_start(token, async || open(source, config, publisher).await)
                .await;
            let Some((mut session, writer, deadline)) = start else {
                return Ok(());
            };
            let result = self
                .capture(&mut session, config, &writer, token, session_open, deadline)
                .await;
            session.shutdown().await;
            result?;
            tokio::select! {
                () = token.cancelled() => return Ok(()),
                () = tokio::time::sleep(RETRY_DELAY) => {}
            }
        }
    }

    async fn capture(
        &mut self,
        session: &mut replication::ReplicationSession<'_>,
        config: &ReaderConfig,
        writer: &JetStreamPublisher,
        token: &CancellationToken,
        session_open: &AtomicBool,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        let _readiness = SessionReadiness(session_open);
        let disconnected = session.disconnected();
        let prefix = tokio::select! {
            biased;
            () = token.cancelled() => return Ok(()),
            () = disconnected.cancelled() => None,
            result = timeout_at(deadline, writer.replay_prefix(
                &config.target, session.confirmed_position(), |position| session.origin(position),
            )) => result.ok().and_then(Result::ok),
        };
        let Some(prefix) = prefix else {
            self.wait_for_recovery(config, writer, token).await;
            return Ok(());
        };
        let position = session.confirmed_position();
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
            session,
            config,
            writer,
            &is_stopping,
            &wait,
            token.cancelled(),
            check,
        );
        let outcome = tokio::select! {
            biased;
            () = disconnected.cancelled() => None,
            outcome = run => Some(outcome),
        };
        let verified = session_open.swap(false, Ordering::Relaxed);
        if verified {
            self.last_failure = None;
            self.gap_reported = false;
        }
        let fate = match outcome {
            Some(outcome) => match outcome.result {
                Ok(()) => {
                    tracing::info!(commits = outcome.commits, "CDC reader shutdown");
                    return Ok(());
                }
                Err(error) if error.fate == SessionFate::Fatal => {
                    return Err(error.source.context("drain"));
                }
                Err(error) => error.fate,
            },
            None if token.is_cancelled() => return Ok(()),
            None if verified => SessionFate::Reopen,
            None => SessionFate::CaptureGap,
        };
        if self.needs_recovery(&fate, position) {
            self.wait_for_recovery(config, writer, token).await;
        } else if fate == SessionFate::Reopen {
            tracing::warn!(target: "wamn::event_reader", "CDC reader will reopen and verify replay");
        }
        Ok(())
    }

    // One replacement can reconcile a lost reply. Further claims at the
    // same PostgreSQL position consume the bounded replay scan.
    fn needs_recovery(&mut self, fate: &SessionFate, position: u64) -> bool {
        match fate {
            SessionFate::Reopen => self
                .reopen_position
                .replace(position)
                .is_some_and(|previous| position <= previous),
            SessionFate::CaptureGap => true,
            SessionFate::Cancelled | SessionFate::Fatal => false,
        }
    }

    async fn wait_for_recovery(
        &mut self,
        config: &ReaderConfig,
        writer: &JetStreamPublisher,
        token: &CancellationToken,
    ) {
        self.report(StartFailure::CaptureGap);
        retry_gap_report(token, async || {
            if tokio::time::timeout(Duration::from_secs(10), writer.report_gap())
                .await
                .is_ok_and(|result| result.is_ok())
            {
                return true;
            }
            tokio::time::timeout(Duration::from_secs(10), writer.last_sequence())
                .await
                .is_ok_and(|result| result.is_err_and(|error| writer.is_revoked(&error)))
        })
        .await;
        // Keep the confirmed position while control owns recovery.
        let recovered = async {
            loop {
                tokio::time::sleep(RETRY_DELAY).await;
                if tokio::time::timeout(
                    CAPTURE_CHECK_TIMEOUT,
                    writer.writer_candidate(&config.target),
                )
                .await
                .is_ok_and(|result| result.is_ok_and(|candidate| !candidate.has_gap()))
                {
                    return;
                }
            }
        };
        tokio::select! {
            () = token.cancelled() => {}
            () = recovered => {}
        }
    }
}

/// Run capture until shutdown or a fatal processing failure.
///
/// # Errors
///
/// Return a fatal processing failure to the process supervisor.
pub async fn run(
    source: &Arc<ReplicationSource>,
    config: &ReaderConfig,
    publisher: &JetStreamPublisher,
    token: &CancellationToken,
    session_open: &AtomicBool,
) -> anyhow::Result<()> {
    Reader::default()
        .run(source, config, publisher, token, session_open)
        .await
}

async fn open<'a>(
    source: &'a ReplicationSource,
    config: &ReaderConfig,
    publisher: &JetStreamPublisher,
) -> Result<
    (
        replication::ReplicationSession<'a>,
        JetStreamPublisher,
        Instant,
    ),
    StartFailure,
> {
    let deadline = Instant::now() + CAPTURE_CHECK_TIMEOUT;
    let candidate = timeout_at(deadline, publisher.writer_candidate(&config.target))
        .await
        .map_err(|_| StartFailure::Broker)?
        .map_err(|_| StartFailure::Broker)?;
    if candidate.has_gap() {
        return Err(StartFailure::CaptureGap);
    }
    let session = timeout_at(deadline, source.open(CancellationToken::new()))
        .await
        .map_err(|_| StartFailure::Database)?
        .map_err(|error| match error.fate {
            SessionFate::CaptureGap => StartFailure::CaptureGap,
            _ => StartFailure::Database,
        })?;
    let disconnected = session.disconnected();
    let writer = tokio::select! {
        biased;
        () = disconnected.cancelled() => return Err(StartFailure::Database),
        result = timeout_at(deadline, publisher.claim_writer(&config.target, candidate)) =>
            result.map_err(|_| StartFailure::Broker)?.map_err(|_| StartFailure::Broker)?,
    };
    Ok((session, writer, deadline))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_failed_start_reports_once_and_retries_until_recovery() {
        use std::sync::atomic::AtomicUsize;
        use tracing_subscriber::layer::SubscriberExt as _;

        struct Reports {
            gaps: Arc<AtomicUsize>,
            broker: Arc<AtomicBool>,
        }

        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Reports {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                event.record(
                    &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                        if field.name() == "event"
                            && format!("{value:?}") == format!("{CAPTURE_GAP_EVENT:?}")
                        {
                            self.gaps.fetch_add(1, Ordering::Relaxed);
                        }
                        if field.name() == "cause" && format!("{value:?}") == "Broker" {
                            self.broker.store(true, Ordering::Relaxed);
                        }
                    },
                );
            }
        }

        let reports = Arc::new(AtomicUsize::default());
        let broker = Arc::new(AtomicBool::default());
        let subscriber = tracing_subscriber::registry().with(Reports {
            gaps: Arc::clone(&reports),
            broker: Arc::clone(&broker),
        });
        let _guard = tracing::subscriber::set_default(subscriber);
        let token = CancellationToken::new();
        let mut reader = Reader::default();
        let unavailable = anyhow::anyhow!("connection unavailable");
        assert_eq!(StartFailure::database(&unavailable), StartFailure::Database);
        let missing = unavailable.context(replication::MissingSlot);
        assert_eq!(StartFailure::database(&missing), StartFailure::CaptureGap);
        reader.report(StartFailure::Broker);
        assert!(broker.load(Ordering::Relaxed));
        assert_eq!(reports.load(Ordering::Relaxed), 0);
        for _ in 0..2 {
            reader.report(StartFailure::Database);
            let ready = Instant::now() + RETRY_DELAY * 3;
            let start = reader.retry_start(&token, async || {
                (Instant::now() >= ready)
                    .then_some(())
                    .ok_or(StartFailure::CaptureGap)
            });
            assert_eq!(
                timeout_at(ready + RETRY_DELAY, start).await.unwrap(),
                Some(())
            );
        }
        assert_eq!(reports.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn repeated_reopen_requires_postgres_progress() {
        let mut reader = Reader::default();
        assert!(!reader.needs_recovery(&SessionFate::Reopen, 12));
        assert!(reader.needs_recovery(&SessionFate::Reopen, 12));
        assert!(!reader.needs_recovery(&SessionFate::Reopen, 24));
        assert!(reader.needs_recovery(&SessionFate::CaptureGap, 36));
    }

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
