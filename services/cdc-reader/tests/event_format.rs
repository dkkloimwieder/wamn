use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context as _, Result};
use bytes::Bytes;
use pg_walstream::CancellationToken;
use tokio::sync::mpsc;
use wamn_cdc_reader::replication::ReplicationSource;
use wamn_event::reader::{EventPublisher, Published, ReaderConfig, TraceHeader, drain};
use wamn_event::{
    Envelope, Op, SourceEvent, TRANSACTION_MESSAGE, TransactionMessage, UNSENT_VALUE,
};
use wamn_registry::Triple;
use wamn_test_infrastructure::{
    containers::{Postgres, start_postgres},
    database,
};

struct Events(mpsc::UnboundedSender<Envelope>);

impl EventPublisher for Events {
    fn payload_limit(&self, _: &str, _: &[TraceHeader]) -> usize {
        1024 * 1024
    }

    fn is_payload_error(&self, _: &anyhow::Error) -> bool {
        false
    }

    fn publish(
        &self,
        _: &str,
        _: &str,
        _: &[TraceHeader],
        payload: &Bytes,
    ) -> impl Future<Output = Result<Published>> + Send {
        std::future::ready(self.record(payload))
    }
}
impl Events {
    fn record(&self, payload: &Bytes) -> Result<Published> {
        let SourceEvent::Cdc(event) = SourceEvent::decode(payload)?;
        self.0
            .send(event)
            .map_err(|_| anyhow::anyhow!("event receiver closed"))?;
        Ok(Published { duplicate: false })
    }
}

async fn setup() -> Result<(
    Postgres,
    sqlx::PgConnection,
    ReplicationSource,
    ReaderConfig,
)> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let postgres = start_postgres().await?;
    let mut admin = wamn_postgres::connect(postgres.admin_url()).await?;
    database::execute(&mut admin, "
        CREATE TABLE item (id integer PRIMARY KEY, code integer NOT NULL, memo text, note text);
        ALTER TABLE item ALTER COLUMN memo SET STORAGE EXTERNAL;
        CREATE TABLE wamn_entity (relation_oid oid PRIMARY KEY, package_id text, entity_id text);
        CREATE TABLE wamn_cdc_exclusion (relation_oid oid PRIMARY KEY, package_id text, relation_id text);
        INSERT INTO wamn_entity VALUES ('item'::regclass, 'orders', 'item');
        CREATE PUBLICATION event_format FOR TABLE item;
    ").await?;
    sqlx::query("SELECT pg_create_logical_replication_slot('event_format', 'pgoutput')")
        .execute(&mut admin)
        .await?;
    let source = ReplicationSource::prepare(postgres.admin_url(), "event_format".into()).await?;
    let config = ReaderConfig {
        target: Triple::new("acme".parse()?, "dev".parse()?, "orders".parse()?),
        stall_threshold: Duration::from_secs(30),
    };
    Ok((postgres, admin, source, config))
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn default_identity_replays_insert_after_primary_key_is_added() -> Result<()> {
    let (_postgres, mut admin, source, config) = setup().await?;
    database::execute(
        &mut admin,
        "
        ALTER TABLE item DROP CONSTRAINT item_pkey;
        INSERT INTO item (id, code) VALUES (1, 9);
    ",
    )
    .await?;
    let ready = AtomicBool::new(true);
    let (sender, mut events) = mpsc::unbounded_channel();
    let publisher = Events(sender);
    let mut session = source
        .open(CancellationToken::new())
        .await
        .map_err(|e| e.source)?;
    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        drain(
            &mut session,
            &config,
            &publisher,
            &ready,
            &|| false,
            std::future::pending(),
        ),
    )
    .await?;
    session.shutdown().await;
    let error = outcome.result.unwrap_err().source;
    assert!(error.to_string().contains("item"), "{error}");

    database::execute(&mut admin, "ALTER TABLE item ADD PRIMARY KEY (code)").await?;
    let mut session = source
        .open(CancellationToken::new())
        .await
        .map_err(|e| e.source)?;
    let row = tokio::select! {
        row = tokio::time::timeout(Duration::from_secs(30), events.recv()) => row?.context("missing insert")?,
        outcome = drain(&mut session, &config, &publisher, &ready, &|| false, std::future::pending()) => {
            outcome.result.map_err(|e| e.source)?;
            anyhow::bail!("reader stopped early")
        }
    };
    session.shutdown().await;
    assert_eq!(row.op, Op::Insert);
    assert!(row.key.len() == 1 && row.key["code"] == "9");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn postgres_row_images_follow_identity_and_primary_key_changes() -> Result<()> {
    let (_postgres, mut admin, source, config) = setup().await?;
    let mut session = source
        .open(CancellationToken::new())
        .await
        .map_err(|e| e.source)?;
    let (sender, mut events) = mpsc::unbounded_channel();
    let publisher = Events(sender);
    let ready = AtomicBool::new(true);
    let scenario = async {
        check_changes(&mut admin, &mut events).await?;
        // Keep the same session and OID. The next Relation must replace the cached key.
        database::execute(
            &mut admin,
            "
            ALTER TABLE item DROP CONSTRAINT item_pkey, ADD PRIMARY KEY (code);
            INSERT INTO item (id, code) VALUES (3, 10);
        ",
        )
        .await?;
        let row = events
            .recv()
            .await
            .context("missing change after migration")?;
        assert!(row.key.len() == 1 && row.key["code"] == "10");
        assert!(row.actor.is_none() && row.depth == 0);
        Ok::<_, anyhow::Error>(())
    };
    let result = tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(30), scenario) => result?,
        outcome = drain(&mut session, &config, &publisher, &ready, &|| false, std::future::pending()) => {
            outcome.result.map_err(|e| e.source)?;
            anyhow::bail!("reader stopped early")
        }
    };
    session.shutdown().await;
    result
}

async fn check_changes(
    admin: &mut sqlx::PgConnection,
    events: &mut mpsc::UnboundedReceiver<Envelope>,
) -> Result<()> {
    let metadata = TransactionMessage {
        app: None,
        user: Some("00000000-0000-4000-8000-000000000001".parse()?),
        depth: 3,
        traceparent: None,
        tracestate: None,
    };
    for full in [false, true] {
        if full {
            sqlx::query("ALTER TABLE item REPLICA IDENTITY FULL")
                .execute(&mut *admin)
                .await?;
        }
        sqlx::query("BEGIN").execute(&mut *admin).await?;
        sqlx::query("SELECT pg_logical_emit_message(true, $1, $2::text)")
            .bind(TRANSACTION_MESSAGE)
            .bind(serde_json::to_string(&metadata)?)
            .execute(&mut *admin)
            .await?;
        database::execute(
            admin,
            "
                INSERT INTO item VALUES (1, 9, repeat('x', 100000), NULL);
                UPDATE item SET note = 'edited';
                UPDATE item SET id = 2;
                DELETE FROM item;
                COMMIT;
            ",
        )
        .await?;
        let mut rows = Vec::new();
        for _ in 0..4 {
            rows.push(events.recv().await.context("missing change")?);
        }
        rows.sort_by_key(|row| row.identity.row_ordinal);
        for (row, (op, key)) in rows.iter().zip([
            (Op::Insert, "1"),
            (Op::Update, "1"),
            (Op::Update, "1"),
            (Op::Delete, "2"),
        ]) {
            assert_eq!(row.op, op);
            assert!(row.key.len() == 1 && row.key["id"] == key);
            assert_eq!(row.actor, metadata.user);
            assert_eq!(row.depth, metadata.depth);
            assert_eq!(row.old.is_some(), full && op != Op::Insert);
            if let Some(old) = &row.old {
                assert!(old["id"] == key && old["code"] == "9");
                assert!(old["memo"].as_str().is_some_and(|s| s.len() == 100_000));
            }
        }
        assert!(
            rows[1].new.as_ref().unwrap()["memo"].as_str() == Some(UNSENT_VALUE)
                && rows[1].new.as_ref().unwrap()["note"] == "edited"
        );
        assert!(
            rows[2].new.as_ref().unwrap()["id"] == "2"
                && rows[2].new.as_ref().unwrap()["code"] == "9"
        );
        assert!(rows[3].new.is_none());
    }
    Ok(())
}
