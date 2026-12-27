//! Change capture with the production PostgreSQL and NATS configurations.

use std::sync::Arc;

use super::*;
use async_nats::ConnectOptions;
use bytes::Bytes;
use tokio::net::TcpListener;
use wamn_event::reader::drain;

struct Capture {
    _platform: Platform,
    options: ConnectOptions,
    url: String,
    stream: jetstream::stream::Stream,
    source: Arc<ReplicationSource>,
    config: ReaderConfig,
    admin: PgConnection,
    observer: PgConnection,
}

impl Capture {
    async fn new(cluster: bool) -> Result<Self> {
        let platform = platform_with_nats(cluster).await?;
        register_projects(&platform).await?;
        platform.publish("dev", Some(2)).await?;
        let target = Triple::new(ORG.parse()?, "dev".parse()?, "billing".parse()?);
        let (_, admin) = platform.env_user("dev").await?;
        let js = jetstream::new(platform.connect(&admin).await?);
        let mut config = source_stream_config(
            &target,
            platform.bootstrap.authority.nats_members(),
            Some(std::time::Duration::from_hours(168)),
        );
        // Expire IDs before the replacement connects so that replay is observable.
        config.duplicate_window = Duration::from_secs(1);
        let stream = create_source_stream(&js, &config, cluster).await?;

        let request = SignUser {
            purpose: UserPurpose::Cdc {
                project: target.project.clone(),
            },
            ..recovery("dev", "billing")?
        };
        let inbox = "_INBOX_cdc-writer-test";
        let (_, permissions) = env_permissions(&request, inbox);
        let (_, credentials) = platform
            .sign_user("dev", name::ENV_WORKER_ACCOUNT, request, &permissions, None)
            .await?;
        let url = platform.nats.url().to_owned();
        let options = platform
            .nats
            .connect_options()
            .credentials(&credentials)?
            .custom_inbox_prefix(inbox)
            .ignore_discovered_servers();

        let postgres = &platform.system.postgres;
        let mut admin = wamn_postgres::connect(postgres.admin_url()).await?;
        database::execute(&mut admin, "
            ALTER ROLE postgres SET wal_sender_timeout = '4s';
            CREATE TABLE retry_source (id integer PRIMARY KEY);
            CREATE TABLE wamn_entity (relation_oid oid PRIMARY KEY, package_id text, entity_id text);
            CREATE TABLE wamn_cdc_exclusion (relation_oid oid PRIMARY KEY, package_id text, relation_id text);
            INSERT INTO wamn_entity VALUES ('retry_source'::regclass, 'billing', 'invoice');
            CREATE PUBLICATION cdc_retry_test FOR TABLE retry_source;
        ").await?;
        sqlx::query("SELECT pg_create_logical_replication_slot($1, 'pgoutput')")
            .bind(RETRY_CAPTURE)
            .execute(&mut admin)
            .await?;
        let source =
            Arc::new(ReplicationSource::prepare(postgres.admin_url(), RETRY_CAPTURE.into()).await?);
        let observer = database::observer(postgres, "postgres").await?;
        Ok(Self {
            _platform: platform,
            options,
            url,
            stream,
            source,
            config: ReaderConfig {
                target,
                stall_threshold: WAIT,
            },
            admin,
            observer,
        })
    }

    async fn publisher(&self, url: &str) -> Result<JetStreamPublisher> {
        Ok(JetStreamPublisher::new(
            self.options.clone().connect(url).await?,
        ))
    }
}

const TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
const TRACESTATE: &str = "vendor=1";

/// Insert the rows `first` to `last` in one transaction that carries a trace.
async fn insert(admin: &mut PgConnection, first: i32, last: i32, tracestate: &str) -> Result<()> {
    let message = TransactionMessage {
        user: None,
        app: None,
        depth: 0,
        traceparent: Some(TRACEPARENT.into()),
        tracestate: Some(tracestate.into()),
    };
    let mut transaction = sqlx::Connection::begin(admin).await?;
    sqlx::query("SELECT pg_logical_emit_message(true, $1, $2::text)")
        .bind(TRANSACTION_MESSAGE)
        .bind(serde_json::to_string(&message)?)
        .execute(&mut *transaction)
        .await?;
    sqlx::query("INSERT INTO retry_source SELECT generate_series($1, $2)")
        .bind(first)
        .bind(last)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(())
}

async fn ready(ready: &AtomicBool) {
    while !ready.load(Ordering::Relaxed) {
        sleep(Duration::from_millis(10)).await;
    }
}

async fn confirmed(observer: &mut PgConnection) -> Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT confirmed_flush_lsn::text FROM pg_replication_slots WHERE slot_name = $1",
    )
    .bind(RETRY_CAPTURE)
    .fetch_one(observer)
    .await?)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn an_empty_publication_stays_ready_and_confirms_unpublished_wal() -> Result<()> {
    let mut capture = Box::pin(Capture::new(false)).await?;
    sqlx::query("ALTER PUBLICATION cdc_retry_test DROP TABLE retry_source")
        .execute(&mut capture.admin)
        .await?;
    let publisher = capture.publisher(&capture.url).await?;
    let reading = AtomicBool::new(false);
    let stop = CancellationToken::new();
    let mut reader = wamn_cdc_reader::Reader::default();
    let run = Box::pin(reader.run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &reading,
    ));
    let observe = async {
        ready(&reading).await;
        let initial = confirmed(&mut capture.observer).await?;
        sqlx::query("INSERT INTO retry_source VALUES (1)")
            .execute(&mut capture.admin)
            .await?;
        while !commit_confirmed(&mut capture.observer, &initial).await? {
            ensure!(reading.load(Ordering::Relaxed), "empty publication lost readiness");
            sleep(Duration::from_millis(20)).await;
        }
        ensure!(reading.load(Ordering::Relaxed), "reader stopped confirming WAL");
        assert_eq!(capture.stream.info().await?.state.messages, 0);
        stop.cancel();
        Ok::<_, anyhow::Error>(())
    };
    timeout(WAIT, async { tokio::try_join!(run, observe) }).await??;
    Ok(())
}

// Interrupt a large transaction after storage but before its last acknowledgement.
const ROWS: i32 = 768;
struct LostReplies<'a> {
    broker: &'a JetStreamPublisher,
    stored: std::sync::atomic::AtomicUsize,
    interrupted: tokio::sync::Notify,
}
impl EventPublisher for LostReplies<'_> {
    fn payload_limit(&self, id: &str, trace: &[TraceHeader]) -> usize {
        self.broker.payload_limit(id, trace)
    }
    fn is_payload_error(&self, error: &anyhow::Error) -> bool {
        self.broker.is_payload_error(error)
    }
    async fn publish(
        &self,
        subject: &str,
        id: &str,
        trace: &[TraceHeader],
        payload: &Bytes,
    ) -> Result<Published> {
        let ack = self.broker.publish(subject, id, trace, payload).await?;
        let stored = self.stored.fetch_add(1, Ordering::Relaxed) + 1;
        if stored == ROWS as usize {
            self.interrupted.notify_one();
            return std::future::pending().await;
        }
        Ok(ack)
    }
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn crash_replays_unconfirmed_events_without_a_gap() -> Result<()> {
    let mut capture = Box::pin(Capture::new(true)).await?;
    let publisher = capture.publisher(&capture.url).await?;
    insert(&mut capture.admin, 1, ROWS, TRACESTATE).await?;
    let before = confirmed(&mut capture.observer).await?;
    let mut input = capture
        .source
        .open(CancellationToken::new())
        .await
        .map_err(|error| error.source)?;
    let faults = LostReplies {
        broker: &publisher,
        stored: std::sync::atomic::AtomicUsize::new(0),
        interrupted: tokio::sync::Notify::new(),
    };
    let publishing = AtomicBool::new(true);
    tokio::select! {
        result = timeout(WAIT, faults.interrupted.notified()) => result?,
        outcome = drain(&mut input, &capture.config, &faults, &publishing, &|| false, std::future::pending()) => {
            outcome.result.map_err(|error|error.source)?;
            anyhow::bail!("reader ended before storage");
        }
    }
    input.shutdown().await;
    drop(input);
    assert_eq!(confirmed(&mut capture.observer).await?, before);
    let last_before_restart = capture.stream.info().await?.state.last_sequence;
    sleep(capture.stream.cached_info().config.duplicate_window * 2).await;
    let commit = commit_position(&capture.stream, 1).await?;
    let stop = CancellationToken::new();
    let reading = AtomicBool::new(false);
    let mut reader = wamn_cdc_reader::Reader::default();
    let replacement = Box::pin(reader.run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &reading,
    ));
    let scenario = async {
        while !commit_confirmed(&mut capture.observer, &commit).await? {
            sleep(Duration::from_millis(20)).await;
        }
        let mut original = std::collections::HashSet::new();
        let mut replayed = std::collections::HashSet::new();
        let state = capture.stream.info().await?.state.clone();
        for sequence in state.first_sequence..=state.last_sequence {
            let message = capture.stream.get_raw_message(sequence).await?;
            let SourceEvent::Cdc(event) = SourceEvent::decode(&message.payload)?;
            let id = message
                .headers
                .get(async_nats::header::NATS_MESSAGE_ID)
                .context("missing message ID")?;
            let target = &capture.config.target;
            assert_eq!(
                id.as_str(),
                wamn_event::msg_id(&target.project, &target.env, &event.identity)
            );
            for (name, value) in [("traceparent", TRACEPARENT), ("tracestate", TRACESTATE)] {
                let header = message.headers.get(name).context("missing trace header")?;
                assert_eq!(header.as_str(), value);
            }
            if sequence <= last_before_restart {
                original.insert(event.identity);
            } else {
                replayed.insert(event.identity);
            }
        }
        assert!(
            replayed == original,
            "replay changed or omitted event identities"
        );
        let mut identity = *original.iter().next().context("no captured events")?;
        for ordinal in 0..ROWS as u64 {
            identity.row_ordinal = ordinal;
            assert!(original.contains(&identity));
        }
        // JetStream refuses more than 64 KiB of headers. The event arrives without this one.
        let long = vec![format!("vendor={}", "x".repeat(200)); 400].join(",");
        insert(&mut capture.admin, ROWS + 1, ROWS + 1, &long).await?;
        let last = loop {
            let last = capture.stream.info().await?.state.last_sequence;
            if last > state.last_sequence {
                break last;
            }
            sleep(Duration::from_millis(20)).await;
        };
        let message = capture.stream.get_raw_message(last).await?;
        assert!(message.headers.get("traceparent").is_some());
        assert!(message.headers.get("tracestate").is_none());
        stop.cancel();
        Ok::<(), anyhow::Error>(())
    };
    timeout(Duration::from_secs(60), async {
        tokio::try_join!(replacement, scenario)
    })
    .await??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn invalidated_slot_stays_live_until_repaired_then_captures() -> Result<()> {
    use std::sync::atomic::AtomicUsize;
    use tracing_subscriber::layer::SubscriberExt as _;
    use wamn_cdc_reader::readiness::{Probes, serve};
    use wamn_env::capture_sql::{create_failover_capture_sql, drop_capture_sql};

    struct Gaps(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Gaps {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    if field.name() == "event" && format!("{value:?}") == "\"CDC_CAPTURE_GAP\"" {
                        self.0.fetch_add(1, Ordering::Relaxed);
                    }
                },
            );
        }
    }

    let mut capture = Box::pin(Capture::new(false)).await?;
    let publisher = capture.publisher(&capture.url).await?;
    database::execute(
        &mut capture.admin,
        "ALTER SYSTEM SET max_slot_wal_keep_size = 0",
    )
    .await?;
    database::execute(&mut capture.admin, "SELECT pg_reload_conf()").await?;
    timeout(WAIT, async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT setting = '0' FROM pg_settings WHERE name = 'max_slot_wal_keep_size'",
        )
        .fetch_one(&mut capture.observer)
        .await?
        {
            sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    database::execute(&mut capture.admin, "SELECT pg_switch_wal()").await?;
    database::execute(&mut capture.admin, "CHECKPOINT").await?;
    let lost: bool = sqlx::query_scalar(
        "SELECT invalidation_reason = 'wal_removed' FROM pg_replication_slots WHERE slot_name = $1",
    )
    .bind(RETRY_CAPTURE)
    .fetch_one(&mut capture.observer)
    .await?;
    assert!(lost);
    database::execute(
        &mut capture.admin,
        "ALTER SYSTEM RESET max_slot_wal_keep_size",
    )
    .await?;
    database::execute(&mut capture.admin, "SELECT pg_reload_conf()").await?;

    let reports = Arc::new(AtomicUsize::default());
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(Gaps(Arc::clone(&reports))),
    );
    let probes = Arc::new(Probes::default());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let client = wamn_http_client::HttpClient::builder(WAIT)
        .https_only(false)
        .build()?;
    let probe = async |path: &str| {
        Ok::<_, anyhow::Error>(
            client
                .request(http::Method::GET, format!("http://{address}/{path}"))
                .send()
                .await?
                .status(),
        )
    };
    let stop = CancellationToken::new();
    let mut reader = wamn_cdc_reader::Reader::default();
    let run = Box::pin(reader.run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &probes.ready,
    ));
    let observe = async {
        while reports.load(Ordering::Relaxed) == 0 {
            sleep(Duration::from_millis(20)).await;
        }
        // Leave the position invalid across a retry.
        for delay in [Duration::ZERO, Duration::from_secs(12)] {
            sleep(delay).await;
            assert_eq!(probe("livez").await?, http::StatusCode::OK);
            assert_eq!(
                probe("readyz").await?,
                http::StatusCode::SERVICE_UNAVAILABLE
            );
            assert_eq!(reports.load(Ordering::Relaxed), 1);
        }
        // Apply the same PostgreSQL repair as control. The service fixture
        // has no Deployment or control Job.
        database::execute(&mut capture.admin, &drop_capture_sql(RETRY_CAPTURE)).await?;
        database::execute(
            &mut capture.admin,
            &create_failover_capture_sql(RETRY_CAPTURE),
        )
        .await?;
        ready(&probes.ready).await;
        assert_eq!(probe("readyz").await?, http::StatusCode::OK);

        sqlx::query("INSERT INTO retry_source VALUES (1)")
            .execute(&mut capture.admin)
            .await?;
        while capture.stream.info().await?.state.messages == 0 {
            sleep(Duration::from_millis(20)).await;
        }
        let message = capture.stream.get_raw_message(1).await?;
        let SourceEvent::Cdc(_) = SourceEvent::decode(&message.payload)?;
        assert_eq!(reports.load(Ordering::Relaxed), 1);
        stop.cancel();
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = serve(listener, Arc::clone(&probes)) => match result {},
        result = timeout(Duration::from_secs(90), async { tokio::try_join!(run, observe) }) => { result??; }
    }
    Ok(())
}
