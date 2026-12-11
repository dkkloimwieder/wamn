use std::convert::Infallible;
use std::future::ready;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use http_body_util::Full;
use hyper::{Method, Response, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::json;
use sqlx::PgConnection;
use tokio::{net::TcpListener, sync::Notify, time};
use tokio_util::sync::CancellationToken;
use wamn_cdc_reader::replication::ReplicationSource;
use wamn_event::reader::{
    EventPublisher, Published, ReaderConfig, ReplicationFrame, ReplicationInput, SessionFate,
};
use wamn_kubernetes::capture_state::CaptureState;
use wamn_kubernetes_client::client::KubernetesApi;
use wamn_registry::Triple;
use wamn_test_infrastructure::{containers::start_postgres, database};

const CAPTURE: &str = "capture_stop";
const WAIT: Duration = Duration::from_secs(15);

struct Publisher {
    sent: AtomicBool,
}

impl EventPublisher for Publisher {
    type Ack = ();

    fn payload_limit(&self, _: &str, _: u64, _: Option<&str>) -> usize {
        1024
    }

    fn is_payload_error(&self, _: &anyhow::Error) -> bool {
        false
    }

    fn is_sequence_error(&self, _: &anyhow::Error) -> bool {
        false
    }

    fn is_predecessor_error(&self, _: &anyhow::Error) -> bool {
        false
    }

    fn is_duplicate_in_process(&self, _: &anyhow::Error) -> bool {
        false
    }

    fn last_sequence(&self) -> impl Future<Output = Result<u64>> + Send {
        ready(Ok(0))
    }

    fn send(
        &self,
        _: &str,
        _: &str,
        _: &Bytes,
        _: u64,
        _: Option<&str>,
    ) -> impl Future<Output = Result<()>> + Send {
        self.sent.store(true, Relaxed);
        ready(Ok(()))
    }

    fn settle(&self, (): ()) -> impl Future<Output = Result<Published>> + Send {
        ready(Ok(Published {
            sequence: 2,
            duplicate: false,
        }))
    }
}

#[derive(Default)]
struct StateApi {
    stopped: AtomicBool,
    hold_read: AtomicBool,
    writing: Notify,
    allow_write: Notify,
    reading_stale: Notify,
    allow_read: Notify,
    reading_stop: Notify,
}

impl StateApi {
    async fn map(&self, method: Method) -> Result<Response<Full<Bytes>>, Infallible> {
        let stopped = if method == Method::PATCH {
            self.writing.notify_one();
            self.allow_write.notified().await;
            self.stopped.store(true, Relaxed);
            true
        } else {
            let stopped = self.stopped.load(Relaxed);
            if self.hold_read.swap(false, Relaxed) {
                self.reading_stale.notify_one();
                self.allow_read.notified().await;
            }
            if stopped {
                self.reading_stop.notify_one();
            }
            stopped
        };
        let mut map = json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {"name": CaptureState::name("reader"), "namespace": "project", "resourceVersion": "1"},
        });
        if stopped {
            map["metadata"]["annotations"] = json!({"wamn.dev/capture-stopped": CAPTURE});
            map["metadata"]["resourceVersion"] = json!("2");
        }
        Ok(Response::new(Full::new(Bytes::from(map.to_string()))))
    }
}

async fn slot_active(observer: &mut PgConnection) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT active FROM pg_replication_slots WHERE slot_name = $1")
            .bind(CAPTURE)
            .fetch_one(observer)
            .await?,
    )
}

async fn wait_until_inactive(observer: &mut PgConnection) -> Result<()> {
    while slot_active(observer).await? {
        time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn a_disconnected_session_does_not_reacquire_the_replication_slot() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let postgres = start_postgres().await?;
    let mut admin = wamn_postgres::connect(postgres.admin_url()).await?;
    database::execute(
        &mut admin,
        "CREATE TABLE stop_source (id integer PRIMARY KEY);
         CREATE PUBLICATION capture_stop FOR TABLE stop_source;",
    )
    .await?;
    sqlx::query("SELECT pg_create_logical_replication_slot($1, 'pgoutput')")
        .bind(CAPTURE)
        .execute(&mut admin)
        .await?;
    let source = ReplicationSource::prepare(postgres.admin_url(), CAPTURE.into()).await?;
    let mut session = source
        .open(CancellationToken::new())
        .await
        .map_err(|failure| failure.source)?;
    let killed: bool = sqlx::query_scalar(
        "SELECT pg_terminate_backend(active_pid, 5000)
         FROM pg_replication_slots WHERE slot_name = $1",
    )
    .bind(CAPTURE)
    .fetch_one(&mut admin)
    .await?;
    assert!(killed);
    sqlx::query("INSERT INTO stop_source VALUES (1)")
        .execute(&mut admin)
        .await?;

    time::timeout(WAIT, async {
        loop {
            match session.next_frame().await {
                Ok(Some(ReplicationFrame::Keepalive { .. })) => {}
                Err(error) => {
                    assert_eq!(error.fate, SessionFate::Reopen);
                    break;
                }
                Ok(_) => panic!("the disconnected session must end before reading new WAL"),
            }
        }
    })
    .await?;
    let mut observer = database::observer(&postgres, "postgres").await?;
    assert!(!slot_active(&mut observer).await?);
    session.shutdown().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn a_replacement_rereads_the_stop_after_acquiring_the_slot() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let postgres = start_postgres().await?;
    let mut admin = wamn_postgres::connect(postgres.admin_url()).await?;
    sqlx::query("ALTER ROLE postgres SET wal_sender_timeout = '2s'")
        .execute(&mut admin)
        .await?;
    database::execute(&mut admin, "
        CREATE TABLE stop_source (id integer PRIMARY KEY);
        CREATE TABLE wamn_entity (relation_oid oid PRIMARY KEY, package_id text, entity_id text);
        CREATE TABLE wamn_cdc_exclusion (relation_oid oid PRIMARY KEY, package_id text, relation_id text);
        INSERT INTO wamn_entity VALUES ('stop_source'::regclass, 'billing', 'invoice');
        CREATE PUBLICATION capture_stop FOR TABLE stop_source;
    ").await?;
    let mut observer = database::observer(&postgres, "postgres").await?;
    sqlx::query("SELECT pg_create_logical_replication_slot($1, 'pgoutput')")
        .bind(CAPTURE)
        .execute(&mut admin)
        .await?;
    let source = Arc::new(ReplicationSource::prepare(postgres.admin_url(), CAPTURE.into()).await?);
    let config = ReaderConfig {
        target: Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?),
        stall_threshold: WAIT,
    };

    let api = Arc::new(StateApi::default());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut kube_config = kube::Config::new(format!("http://{}", listener.local_addr()?).parse()?);
    kube_config.default_namespace = "project".into();
    let state = CaptureState::new(&KubernetesApi::from_config(kube_config)?, "reader");
    let serve = async {
        loop {
            let (socket, _) = match listener.accept().await {
                Ok(connection) => connection,
                Err(error) => return Err::<(), anyhow::Error>(error.into()),
            };
            let api = Arc::clone(&api);
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(socket),
                        service_fn(|request| api.map(request.method().clone())),
                    )
                    .await;
            });
        }
    };
    let first = CancellationToken::new();
    let first_ready = AtomicBool::new(false);
    let first_publisher = Publisher {
        sent: AtomicBool::new(false),
    };
    let second = CancellationToken::new();
    let second_ready = AtomicBool::new(false);
    let second_publisher = Publisher {
        sent: AtomicBool::new(false),
    };

    let position = async |observer: &mut PgConnection| {
        sqlx::query_as::<_, (Option<i32>, String)>(
            "SELECT active_pid, confirmed_flush_lsn::text
                 FROM pg_replication_slots WHERE slot_name = $1",
        )
        .bind(CAPTURE)
        .fetch_one(observer)
        .await
    };
    let (_, before) = position(&mut observer).await?;
    sqlx::query("INSERT INTO stop_source VALUES (1)")
        .execute(&mut admin)
        .await?;
    let scenario = async {
        api.writing.notified().await;
        let (pid, _) = position(&mut observer).await?;
        assert!(
            pid.is_some(),
            "the reader must hold the slot during the write"
        );
        // Hold the ConfigMap write beyond the walsender timeout.
        time::sleep(Duration::from_secs(4)).await;
        assert_eq!(position(&mut observer).await?, (pid, before));
        api.hold_read.store(true, Relaxed);
        let replacement = wamn_cdc_reader::run(
            &source,
            &config,
            &second_publisher,
            &second,
            &second_ready,
            &state,
        );
        let race = async {
            api.reading_stale.notified().await;
            api.allow_write.notify_one();
            wait_until_inactive(&mut observer).await?;
            api.allow_read.notify_one();
            api.reading_stop.notified().await;
            wait_until_inactive(&mut observer).await?;
            assert!(!second_publisher.sent.load(Relaxed));
            assert!(!second_ready.load(Relaxed));
            second.cancel();
            first.cancel();
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(replacement, race)?;
        Ok::<_, anyhow::Error>(())
    };
    Box::pin(time::timeout(WAIT, async {
        tokio::select! {
            result = serve => result,
            result = async {
                tokio::try_join!(
                    wamn_cdc_reader::run(&source, &config, &first_publisher, &first, &first_ready, &state),
                    scenario,
                )?;
                Ok(())
            } => result,
        }
    })).await??;
    Ok(())
}
