//! Serve the reader's replication health to Kubernetes.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use http_body_util::Empty;
use hyper::body::Bytes;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

/// The session state used by the HTTP probes.
#[derive(Debug, Default)]
pub struct Probes {
    /// Whether the reader can advance capture.
    pub ready: AtomicBool,
}

pub(super) struct SessionReadiness<'a>(&'a AtomicBool);

pub(super) fn open_session(open: &AtomicBool, ready: bool) -> SessionReadiness<'_> {
    open.store(ready, Ordering::Relaxed);
    SessionReadiness(open)
}

impl Drop for SessionReadiness<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// Serve `GET /readyz` and `GET /livez` while the listener is active.
pub async fn serve(listener: TcpListener, probes: Arc<Probes>) -> ! {
    loop {
        let (socket, _) = match listener.accept().await {
            Ok(connection) => connection,
            Err(error) => {
                tracing::warn!(%error, "could not accept CDC probe connection");
                tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                continue;
            }
        };
        let probes = Arc::clone(&probes);
        tokio::spawn(async move {
            let service = service_fn(|request| {
                let status = status(&request, &probes);
                async move {
                    let mut response = Response::new(Empty::<Bytes>::new());
                    *response.status_mut() = status;
                    Ok::<_, Infallible>(response)
                }
            });
            let connection = http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket), service);
            let _ = tokio::time::timeout(Duration::from_secs(5), connection).await;
        });
    }
}

fn status<B>(request: &Request<B>, probes: &Probes) -> StatusCode {
    let ready = probes.ready.load(Ordering::Relaxed);
    match (request.method(), request.uri().path()) {
        (&Method::GET, "/readyz") if ready => StatusCode::OK,
        (&Method::GET, "/livez") => StatusCode::OK,
        (&Method::GET, "/readyz") => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::NOT_FOUND,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use wamn_event::reader::{
        EventPublisher, Published, ReaderConfig, RelationClassification, ReplicationFrame,
        ReplicationInput, SessionFailure, drain,
    };

    use super::*;

    #[test]
    fn readiness_follows_the_session() {
        let request = Request::get("/readyz").body(()).unwrap();
        let probes = Probes::default();
        assert_eq!(status(&request, &probes), StatusCode::SERVICE_UNAVAILABLE);
        {
            let _readiness = open_session(&probes.ready, true);
            assert_eq!(status(&request, &probes), StatusCode::OK);
        }
        assert_eq!(status(&request, &probes), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[derive(Default)]
    struct Transaction {
        frame: usize,
        missing: bool,
        replay: usize,
        confirmed: Option<u64>,
        after_rows: Option<tokio::sync::mpsc::Receiver<ReplicationFrame<()>>>,
    }

    impl ReplicationInput for Transaction {
        type Row = ();

        async fn next_frame(&mut self) -> Result<Option<ReplicationFrame<()>>, SessionFailure> {
            if self.replay > 0 {
                self.replay -= 1;
                return Ok(Some(if self.replay == 1 {
                    ReplicationFrame::Begin {
                        txid: 0,
                        commit_ts: std::time::SystemTime::UNIX_EPOCH.into(),
                        commit_lsn: 5,
                    }
                } else {
                    ReplicationFrame::Commit {
                        commit_lsn: 5,
                        end_lsn: 6,
                    }
                }));
            }
            if self.frame >= 4
                && let Some(receiver) = &mut self.after_rows
            {
                return Ok(receiver.recv().await);
            }
            self.frame += 1;
            Ok(Some(match self.frame {
                1 => ReplicationFrame::Begin {
                    txid: 1,
                    commit_ts: std::time::SystemTime::UNIX_EPOCH.into(),
                    commit_lsn: 10,
                },
                2..=1025 => ReplicationFrame::Row {
                    op: wamn_event::Op::Insert,
                    schema: "orders".into(),
                    table: "orders".into(),
                    relation_oid: 1,
                    old: None,
                    new: Some(()),
                    replica_key: Arc::default(),
                    unavailable: Vec::new(),
                },
                1026 => ReplicationFrame::Commit {
                    commit_lsn: 10,
                    end_lsn: 11,
                },
                _ => std::future::pending().await,
            }))
        }

        fn relation_classification(
            &mut self,
            _: &str,
            _: u32,
        ) -> impl Future<Output = Result<RelationClassification, SessionFailure>> + Send {
            if self.missing {
                return std::future::ready(Err(SessionFailure {
                    fate: wamn_event::reader::SessionFate::Fatal,
                    source: anyhow::anyhow!("missing mapping"),
                }));
            }
            std::future::ready(Ok(RelationClassification::Entity {
                package_id: "orders".parse().unwrap(),
                entity_id: "order".into(),
            }))
        }

        fn key_columns(
            &mut self,
            _: u32,
        ) -> impl Future<Output = Result<Vec<String>, SessionFailure>> + Send {
            std::future::ready(Ok(Vec::new()))
        }

        fn decode_row(
            (): &(),
        ) -> Result<serde_json::Map<String, serde_json::Value>, SessionFailure> {
            Ok(serde_json::Map::new())
        }

        fn origin(&self, _: u64) -> (u64, u32) {
            (1, 1)
        }
        fn confirmed_position(&self) -> u64 {
            self.confirmed.unwrap_or_default()
        }
        fn confirm(&mut self, position: u64) {
            *self
                .confirmed
                .as_mut()
                .expect("transaction is still in flight") = position;
        }
    }

    #[derive(Default)]
    struct Broker {
        retry: bool,
        started: Option<tokio::time::Instant>,
        full: bool,
        oversized: bool,
        attempts: AtomicUsize,
    }

    impl EventPublisher for Broker {
        fn payload_limit(&self, _: &str) -> usize {
            if self.oversized { 0 } else { usize::MAX }
        }
        fn is_payload_error(&self, _: &anyhow::Error) -> bool {
            false
        }
        fn is_capacity_error(&self, _: &anyhow::Error) -> bool {
            self.full
        }
        async fn publish(&self, _: &str, _: &str, payload: &Bytes) -> anyhow::Result<Published> {
            self.attempts.fetch_add(1, Ordering::Relaxed);
            anyhow::ensure!(!self.full, "stream full");
            if self.retry {
                return std::future::pending().await;
            }
            if let Some(start) = self.started {
                let wamn_event::SourceEvent::Cdc(event) = wamn_event::SourceEvent::decode(payload)?;
                let delay = Duration::from_secs(200 * (event.identity.row_ordinal + 1));
                tokio::time::sleep_until(start + delay).await;
            } else {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            Ok(Published { duplicate: false })
        }
    }

    fn config() -> ReaderConfig {
        ReaderConfig {
            target: wamn_registry::Triple::new(
                "acme".parse().unwrap(),
                "dev".parse().unwrap(),
                "orders".parse().unwrap(),
            ),
            stall_threshold: Duration::from_secs(30),
        }
    }

    async fn probe_during_publish(retry: bool) {
        let probes = Probes::default();
        let _readiness = open_session(&probes.ready, true);
        let config = config();
        let broker = Broker {
            retry,
            ..Broker::default()
        };
        let mut input = Transaction::default();
        let mut run = std::pin::pin!(drain(
            &mut input,
            &config,
            &broker,
            &probes.ready,
            &|| false,
            std::future::pending()
        ));
        // The next publishes are retries or rows released by acknowledgements.
        let mut previous = 0;
        for seconds in [1, 99] {
            assert!(
                tokio::time::timeout(Duration::from_secs(seconds), &mut run)
                    .await
                    .is_err()
            );
            let attempts = broker.attempts.load(Ordering::Relaxed);
            assert!(attempts > previous);
            previous = attempts;
        }
        for path in ["/livez", "/readyz"] {
            assert_eq!(
                status(&Request::get(path).body(()).unwrap(), &probes),
                StatusCode::OK
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_replication_channel_can_wait_out_publish_retries() {
        struct Feedback;
        impl crate::replication::PausedFeedback for Feedback {
            fn report(
                &mut self,
            ) -> impl Future<Output = Result<u64, pg_walstream::ReplicationError>> {
                std::future::ready(Ok(0))
            }
        }
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        let mut input = Transaction {
            frame: 0,
            replay: 0,
            missing: false,
            confirmed: None,
            after_rows: Some(receiver),
        };
        let start = tokio::time::Instant::now();
        let broker = Broker {
            started: Some(start),
            ..Broker::default()
        };
        let probes = Probes::default();
        let _readiness = open_session(&probes.ready, true);
        let config = config();
        let pump = async move {
            let token = tokio_util::sync::CancellationToken::new();
            let mut reported = 0;
            // The first keepalive pauses reads. The second fills the channel.
            for wal_end in 1..=3 {
                assert!(
                    crate::replication::deliver_frame(
                        &sender,
                        ReplicationFrame::Keepalive { wal_end },
                        &token,
                        &mut Feedback,
                        &mut reported,
                    )
                    .await
                    .unwrap()
                );
            }
            assert!(start.elapsed() >= Duration::from_mins(10));
        };
        let (sent, outcome) = tokio::join!(
            tokio::time::timeout(Duration::from_mins(11), pump),
            drain(
                &mut input,
                &config,
                &broker,
                &probes.ready,
                &|| false,
                std::future::pending()
            )
        );
        sent.unwrap();
        outcome.result.unwrap();
        assert_eq!(
            status(&Request::get("/livez").body(()).unwrap(), &probes),
            StatusCode::OK
        );
    }

    #[tokio::test(start_paused = true)]
    async fn expired_publishing_ends_the_session_and_clears_readiness() {
        use wamn_event::reader::PUBLISH_WAIT;
        let probes = Probes::default();
        let mut reader = crate::Reader::default();
        let token = tokio_util::sync::CancellationToken::new();
        let config = config();
        let broker = Broker {
            retry: true,
            ..Broker::default()
        };
        let mut input = Transaction::default();
        let mut run = std::pin::pin!(reader.capture(
            &mut input,
            &config,
            &broker,
            &token,
            &probes.ready,
            tokio_util::sync::CancellationToken::new(),
        ));
        let ready = Request::get("/readyz").body(()).unwrap();
        let live = Request::get("/livez").body(()).unwrap();
        let second = Duration::from_secs(1);
        assert!(
            tokio::time::timeout(PUBLISH_WAIT.checked_sub(second).unwrap(), &mut run)
                .await
                .is_err()
        );
        assert_eq!(status(&ready, &probes), StatusCode::OK);
        tokio::time::timeout(2 * second, &mut run).await.unwrap();
        assert_eq!(status(&ready, &probes), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(status(&live, &probes), StatusCode::OK);
    }

    #[derive(Default)]
    struct Reports {
        processing: AtomicUsize,
        mappings: AtomicUsize,
        waits: AtomicUsize,
        errors: AtomicUsize,
    }

    struct Observe(Arc<Reports>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Observe {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if *event.metadata().level() == tracing::Level::ERROR {
                self.0.errors.fetch_add(1, Ordering::Relaxed);
            }
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    if field.name() == "table" && format!("{value:?}") == "orders" {
                        self.0.mappings.fetch_add(1, Ordering::Relaxed);
                    }
                    if field.name() == "event" {
                        match format!("{value:?}").as_str() {
                            "\"CDC_PROCESSING_FAILED\"" => {
                                self.0.processing.fetch_add(1, Ordering::Relaxed);
                            }
                            "\"CDC_PUBLISH_STALLED\"" => {
                                self.0.waits.fetch_add(1, Ordering::Relaxed);
                            }
                            _ => {}
                        }
                    }
                },
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_stream_reports_a_wait_without_an_error() {
        use tracing_subscriber::layer::SubscriberExt as _;
        let reports = Arc::new(Reports::default());
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(Observe(Arc::clone(&reports))),
        );
        let broker = Broker {
            full: true,
            ..Broker::default()
        };
        let result = tokio::time::timeout(
            Duration::from_secs(65),
            drain(
                &mut Transaction::default(),
                &config(),
                &broker,
                &AtomicBool::new(true),
                &|| false,
                std::future::pending(),
            ),
        )
        .await;
        assert!(result.is_err());
        assert!(reports.waits.load(Ordering::Relaxed) > 0);
        assert_eq!(reports.errors.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn missing_mapping_reports_until_the_reader_can_retry_the_row() {
        use tokio_util::sync::CancellationToken;
        use tracing_subscriber::layer::SubscriberExt as _;
        let reports = Arc::new(Reports::default());
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(Observe(Arc::clone(&reports))),
        );
        let mut reader = crate::Reader::default();
        let probes = Probes::default();
        let broker = Broker::default();
        let token = CancellationToken::new();
        let config = config();
        let mut input = Transaction {
            missing: true,
            confirmed: Some(0),
            ..Default::default()
        };
        for expected in [1, 1, 1, 2] {
            // Lost feedback makes the server replay the preceding commit.
            input.confirmed = Some(0);
            input.replay = 2;
            input.frame = 0;
            reader
                .capture(
                    &mut input,
                    &config,
                    &broker,
                    &token,
                    &probes.ready,
                    CancellationToken::new(),
                )
                .await;
            assert_eq!(
                status(&Request::get("/readyz").body(()).unwrap(), &probes),
                StatusCode::SERVICE_UNAVAILABLE
            );
            assert_eq!(
                status(&Request::get("/livez").body(()).unwrap(), &probes),
                StatusCode::OK
            );
            assert_eq!(broker.attempts.load(Ordering::Relaxed), 0);
            assert_eq!(input.confirmed_position(), 6);
            assert_eq!(reports.mappings.load(Ordering::Relaxed), expected);
            tokio::time::sleep(crate::RETRY_DELAY).await;
        }
        input.frame = 0;
        input.missing = false;
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        input.after_rows = Some(receiver);
        sender
            .send(ReplicationFrame::Commit {
                commit_lsn: 10,
                end_lsn: 11,
            })
            .await
            .unwrap();
        {
            let mut capture = std::pin::pin!(reader.capture(
                &mut input,
                &config,
                &broker,
                &token,
                &probes.ready,
                CancellationToken::new()
            ));
            assert!(
                tokio::time::timeout(Duration::from_secs(31), &mut capture)
                    .await
                    .is_err()
            );
            assert_eq!(
                status(&Request::get("/readyz").body(()).unwrap(), &probes),
                StatusCode::OK
            );
        }
        assert!(broker.attempts.load(Ordering::Relaxed) > 0);
        assert_eq!(input.confirmed_position(), 11);
    }

    #[tokio::test(start_paused = true)]
    async fn a_protected_event_stops_capture_once_across_reopened_sessions() {
        use tokio_util::sync::CancellationToken;
        use tracing_subscriber::layer::SubscriberExt as _;
        let reports = Arc::new(Reports::default());
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(Observe(Arc::clone(&reports))),
        );
        let mut reader = crate::Reader::default();
        let probes = Probes::default();
        let broker = Broker {
            oversized: true,
            ..Broker::default()
        };
        let token = CancellationToken::new();
        for _ in 0..2 {
            reader
                .capture(
                    &mut Transaction::default(),
                    &config(),
                    &broker,
                    &token,
                    &probes.ready,
                    CancellationToken::new(),
                )
                .await;
            assert_eq!(
                status(&Request::get("/readyz").body(()).unwrap(), &probes),
                StatusCode::SERVICE_UNAVAILABLE
            );
            assert_eq!(
                status(&Request::get("/livez").body(()).unwrap(), &probes),
                StatusCode::OK
            );
        }
        // A successful open alone cannot clear a processing failure.
        let mut input = Transaction::default();
        let config = config();
        let retry = Broker::default();
        let mut capture = std::pin::pin!(reader.capture(
            &mut input,
            &config,
            &retry,
            &token,
            &probes.ready,
            CancellationToken::new()
        ));
        assert!(
            tokio::time::timeout(Duration::from_secs(31), &mut capture)
                .await
                .is_err()
        );
        assert!(retry.attempts.load(Ordering::Relaxed) > 0);
        assert_eq!(
            status(&Request::get("/readyz").body(()).unwrap(), &probes),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(reports.processing.load(Ordering::Relaxed), 1);
        assert_eq!(broker.attempts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn probes_stay_healthy_during_publish_retries() {
        probe_during_publish(true).await;
    }

    #[tokio::test(start_paused = true)]
    async fn probes_stay_healthy_while_a_large_transaction_gets_acknowledgements() {
        probe_during_publish(false).await;
    }
}
