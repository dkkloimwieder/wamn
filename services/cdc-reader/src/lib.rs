//! Run the change capture process.

pub mod readiness;
pub mod replication;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use wamn_broker::publisher::JetStreamPublisher;
use wamn_event::reader::{ReaderConfig, SessionFate, drain};

use crate::replication::ReplicationSource;

const CAPTURE_GAP_EVENT: &str = "CDC_CAPTURE_GAP";

// Space out failed starts without waiting a full startup deadline.
const RETRY_DELAY: Duration = Duration::from_secs(10);

/// Reports span all startup stages until PostgreSQL opens the session.
#[derive(Debug, Default)]
pub struct Reader {
    gap_reported: bool,
    processing_failed: bool,
    mapping_report: Option<(Arc<str>, Arc<str>, tokio::time::Instant)>,
    last_failure: Option<StartFailure>,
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

    /// Run capture until shutdown. Retry failed sessions from the confirmed position.
    pub async fn run(
        &mut self,
        source: &Arc<ReplicationSource>,
        config: &ReaderConfig,
        publisher: &JetStreamPublisher,
        token: &CancellationToken,
        ready: &AtomicBool,
    ) -> anyhow::Result<()> {
        let monitor = token.child_token();
        source.start_monitor(monitor.clone());
        let _monitor_shutdown = monitor.drop_guard();
        loop {
            let start = self.retry_start(token, async || open(source).await).await;
            let Some(mut session) = start else {
                return Ok(());
            };
            let disconnected = session.disconnected();
            self.capture(&mut session, config, publisher, token, ready, disconnected)
                .await;
            session.shutdown().await;
            tokio::select! {
                () = token.cancelled() => return Ok(()),
                () = tokio::time::sleep(RETRY_DELAY) => {}
            }
        }
    }

    async fn capture(
        &mut self,
        session: &mut impl wamn_event::reader::ReplicationInput,
        config: &ReaderConfig,
        publisher: &impl wamn_event::reader::EventPublisher,
        token: &CancellationToken,
        ready: &AtomicBool,
        disconnected: CancellationToken,
    ) {
        let _readiness = readiness::open_session(ready, !self.processing_failed);
        self.last_failure = None;
        self.gap_reported = false;
        let stopping = || token.is_cancelled();
        let run = drain(
            session,
            config,
            publisher,
            ready,
            &stopping,
            token.cancelled(),
        );
        let outcome = tokio::select! {
            biased;
            () = disconnected.cancelled() => None,
            outcome = run => Some(outcome),
        };
        let progressed = outcome.as_ref().is_some_and(|outcome| outcome.commits > 0);
        let fate = match outcome {
            Some(outcome) => match outcome.result {
                Ok(()) => {
                    tracing::info!(commits = outcome.commits, "CDC reader shutdown");
                    return;
                }
                Err(error) => error.fate,
            },
            None if token.is_cancelled() => return,
            None => SessionFate::Reopen,
        };
        // A replayed commit can precede the same stalled row on every retry.
        if progressed && !matches!(fate, SessionFate::Mapping { .. }) {
            self.processing_failed = false;
            self.mapping_report = None;
        }
        match fate {
            SessionFate::Mapping { schema, table } => {
                self.processing_failed = true;
                if self.mapping_report.as_ref().is_none_or(
                    |(previous_schema, previous_table, last)| {
                        previous_schema != &schema
                            || previous_table != &table
                            || last.elapsed() >= config.stall_threshold
                    },
                ) {
                    tracing::error!(target: "wamn::event_reader", event = "CDC_MAPPING_STALLED",
                        %schema, %table, "Waiting for a valid relation mapping. The reader holds the replication position.");
                    self.mapping_report = Some((schema, table, tokio::time::Instant::now()));
                }
            }
            SessionFate::Fatal if !self.processing_failed => {
                self.processing_failed = true;
                tracing::error!(target: "wamn::event_reader", event = "CDC_PROCESSING_FAILED",
                    "CDC processing stopped. The reader will retry from the confirmed position.");
            }
            SessionFate::CaptureGap => self.report(StartFailure::CaptureGap),
            SessionFate::Reopen => {
                tracing::warn!(target: "wamn::event_reader", "CDC reader will reopen from the PostgreSQL position");
            }
            _ => {}
        }
    }
}

async fn open(
    source: &ReplicationSource,
) -> Result<replication::ReplicationSession<'_>, StartFailure> {
    tokio::time::timeout(
        Duration::from_secs(30),
        source.open(CancellationToken::new()),
    )
    .await
    .map_err(|_| StartFailure::Database)?
    .map_err(|error| match error.fate {
        SessionFate::CaptureGap => StartFailure::CaptureGap,
        _ => StartFailure::Database,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Instant, timeout_at};

    #[tokio::test(start_paused = true)]
    async fn a_failed_start_reports_once_and_retries_until_recovery() {
        use std::sync::atomic::{AtomicUsize, Ordering};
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
}
