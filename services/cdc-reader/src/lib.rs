//! Run the change capture process.

pub mod readiness;
pub mod replication;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use wamn_broker::publisher::JetStreamPublisher;
use wamn_event::reader::{ReaderConfig, SessionFailure, SessionFate, drain};
use wamn_registry::ProjectId;

use crate::replication::ReplicationSource;

const CAPTURE_GAP_EVENT: &str = "CDC_CAPTURE_GAP";

// Space out failed starts without waiting a full startup deadline.
const RETRY_DELAY: Duration = Duration::from_secs(10);

/// Reports span all startup stages until PostgreSQL opens the session.
#[derive(Debug, Default)]
pub struct Reader {
    gap_reported: bool,
    processing_failed: bool,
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

// Keep the operation context when a driver error can contain connection details.
fn start_cause(error: &anyhow::Error) -> String {
    if let Some(missing) = error.downcast_ref::<replication::MissingSlot>() {
        return missing.to_string();
    }
    if let Some(database) = error.downcast_ref::<sqlx::Error>() {
        return wamn_postgres::postgres_error_detail(database);
    }
    if let Some(connect) = error.downcast_ref::<async_nats::ConnectError>() {
        if connect.kind() == async_nats::ConnectErrorKind::Io
            && let Some(io) = error.root_cause().downcast_ref::<std::io::Error>()
        {
            return format!("connect to NATS: {}", io.kind());
        }
        return format!("connect to NATS: {}", connect.kind());
    }
    if let Some(io) = error.root_cause().downcast_ref::<std::io::Error>() {
        return format!("{error}: {}", io.kind());
    }
    error.to_string()
}

impl Reader {
    fn report(&mut self, project: &ProjectId, failure: StartFailure, cause: &anyhow::Error) {
        if self.last_failure == Some(failure) {
            return;
        }
        self.last_failure = Some(failure);
        if failure == StartFailure::CaptureGap {
            if !self.gap_reported {
                tracing::error!(target: "wamn::event_reader", event = CAPTURE_GAP_EVENT, %project, cause = %start_cause(cause),
                    "Capture stopped. Follow CDC capture gap recovery.");
                self.gap_reported = true;
            }
        } else {
            tracing::error!(target: "wamn::event_reader", event = "CDC_START_FAILED",
                %project, stage = ?failure, cause = %start_cause(cause), "CDC reader will retry startup");
        }
    }

    /// Keep the reader live while a prerequisite for capture is unavailable.
    pub async fn retry_start<T>(
        &mut self,
        token: &CancellationToken,
        project: &ProjectId,
        attempt: impl AsyncFn() -> Result<T, (StartFailure, anyhow::Error)>,
    ) -> Option<T> {
        loop {
            tokio::select! {
                biased;
                () = token.cancelled() => return None,
                result = attempt() => match result {
                    Ok(value) => return Some(value),
                    Err((failure, cause)) => self.report(project, failure, &cause),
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
            let start = self
                .retry_start(token, &config.target.project, async || {
                    open(source, &config.target.project).await
                })
                .await;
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
        mut disconnected: tokio::sync::watch::Receiver<Option<String>>,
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
        let project = &config.target.project;
        let reopen = |cause: &dyn std::fmt::Display| {
            tracing::warn!(target: "wamn::event_reader", %project, %cause, "CDC reader will reopen from the PostgreSQL position");
        };
        let outcome = tokio::select! {
            biased;
            _ = disconnected.changed() => {
                if !token.is_cancelled() {
                    reopen(&disconnected.borrow().as_deref().unwrap_or("replication connection closed"));
                }
                return;
            }
            outcome = run => outcome,
        };
        if outcome.commits > 0 {
            self.processing_failed = false;
        }
        let Err(SessionFailure {
            fate,
            source: cause,
        }) = outcome.result
        else {
            tracing::info!(commits = outcome.commits, "CDC reader shutdown");
            return;
        };
        match fate {
            SessionFate::Fatal if !self.processing_failed => {
                self.processing_failed = true;
                tracing::error!(target: "wamn::event_reader", event = "CDC_PROCESSING_FAILED", %project, %cause,
                    "CDC processing stopped. The reader will retry from the confirmed position.");
            }
            SessionFate::CaptureGap => self.report(project, StartFailure::CaptureGap, &cause),
            SessionFate::Reopen => reopen(&cause),
            _ => {}
        }
    }
}

#[tracing::instrument(skip_all, fields(%project))]
async fn open<'a>(
    source: &'a ReplicationSource,
    project: &ProjectId,
) -> Result<replication::ReplicationSession<'a>, (StartFailure, anyhow::Error)> {
    tokio::time::timeout(
        Duration::from_secs(30),
        source.open(CancellationToken::new()),
    )
    .await
    .map_err(|error| (StartFailure::Database, error.into()))?
    .map_err(|error| {
        let failure = match error.fate {
            SessionFate::CaptureGap => StartFailure::CaptureGap,
            _ => StartFailure::Database,
        };
        (failure, error.source)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Instant, timeout_at};

    #[test]
    fn nats_refusal_reports_only_the_error_type() {
        let refusal = async_nats::ConnectErrorKind::AuthorizationViolation;
        let error = anyhow::Error::from(async_nats::ConnectError::with_source(
            refusal,
            "private detail",
        ))
        .context("connect to NATS");
        let cause = start_cause(&error);
        assert!(cause.contains(&refusal.to_string()));
        assert!(!cause.contains("private detail"));
    }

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
                        if field.name() == "cause"
                            && format!("{value:?}")
                                .ends_with(&std::io::ErrorKind::ConnectionRefused.to_string())
                        {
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
        let project = "orders".parse().unwrap();
        let refused =
            anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::ConnectionRefused))
                .context("connect to NATS");
        reader.report(&project, StartFailure::Broker, &refused);
        assert!(broker.load(Ordering::Relaxed));
        assert_eq!(reports.load(Ordering::Relaxed), 0);
        for _ in 0..2 {
            reader.report(&project, StartFailure::Database, &refused);
            let ready = Instant::now() + RETRY_DELAY * 3;
            let start = reader.retry_start(&token, &project, async || {
                (Instant::now() >= ready).then_some(()).ok_or_else(|| {
                    (
                        StartFailure::CaptureGap,
                        anyhow::anyhow!(replication::MissingSlot),
                    )
                })
            });
            assert_eq!(
                timeout_at(ready + RETRY_DELAY, start).await.unwrap(),
                Some(())
            );
        }
        assert_eq!(reports.load(Ordering::Relaxed), 1);
    }
}
