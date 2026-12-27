//! Deliver the topic messages of an edge device to the prepared handlers.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use async_nats::jetstream::{self, consumer::PullConsumer};
use futures_util::StreamExt as _;
use serde_json::{Value, json};
use wamn_app::app_config::AppConfig;
use wamn_event::{DEPTH_HEADER, MAX_DEPTH, TopicSource};
use wamn_identity_protocol::WORKFLOW_USER_NAME;
use wamn_plugin::HELD_BYTES;
use wamn_routes::edge_call as wire;
use wamn_test_infrastructure::{containers, database, identity};

use super::super::handler::subscriptions;
use super::handlers::{Fixture, fixture, host, input, nats, project, settled};

const DEVICE: &str = "scale";
const TOPIC: &str = "edge_device.reading.captured";
/// The longest wait for one call of the handler.
const CALL_WAIT: Duration = Duration::from_secs(30);

/// Publish one message as the device does and give its sequence in the stream.
async fn publish(
    broker: &jetstream::Context,
    app: &AppConfig,
    id: &str,
    depth: &str,
    body: String,
) -> anyhow::Result<u64> {
    let subject = wamn_event::topic_subject(
        &app.org,
        &app.project,
        &app.env,
        &TopicSource::Device(DEVICE.parse()?),
        &TOPIC.parse()?,
    );
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Nats-Msg-Id", id);
    headers.insert(DEPTH_HEADER, depth);
    let ack = broker
        .publish_with_headers(subject, headers, body.into())
        .await?
        .await?;
    Ok(ack.sequence)
}

/// Stand in for a real edge with `reading.publish`. It answers each call and publishes the
/// reading with the depth of the call. The tests of `wamn-edge` cover the real edge.
async fn device(
    broker: jetstream::Context,
    app: AppConfig,
    mut calls: async_nats::Subscriber,
    depths: tokio::sync::mpsc::UnboundedSender<u32>,
) -> anyhow::Result<()> {
    while let Some(call) = calls.next().await {
        let headers = call.headers.context("a call without headers")?;
        let header = |name| headers.get(name).context("a missing call header");
        assert_eq!(header(wire::PATH)?.as_str(), "/reading/publish");
        let depth = header(DEPTH_HEADER)?.as_str();
        depths.send(depth.parse()?)?;
        let request: Value = serde_json::from_slice(&call.payload)?;
        let id = uuid::Uuid::new_v4().to_string();
        publish(&broker, &app, &id, depth, request[0]["value"].to_string()).await?;
        let mut answer = async_nats::HeaderMap::new();
        answer.insert(wire::STATUS, "200");
        let reply = call.reply.context("a call without a reply subject")?;
        broker
            .client()
            .publish_with_headers(reply, answer, "[]".into())
            .await?;
    }
    Ok(())
}

/// Create the device `scale` and allow `app` to call it.
async fn allow_device(admin: &mut sqlx::PgConnection, app: &AppConfig) -> anyhow::Result<()> {
    let mut tx = wamn_postgres::provisioning_transaction::provisioning_transaction(admin).await?;
    let connection: sqlx::types::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.connection
            (name, integration_type, auth_type, target_id, active_generation, service_principal_id)
         VALUES ($1, 'edge', 'none', uuidv7(), 1, uuidv7()) RETURNING id",
    )
    .bind(DEVICE)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO platform.connection_generation (connection_id, generation, parameters)
         VALUES ($1, 1, '{}')",
    )
    .bind(connection)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO platform.connection_app (connection, app) VALUES ($1, $2)")
        .bind(connection)
        .bind(app.app.as_str())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// A host with the handlers of `reading.captured` and their consumers.
struct Delivery {
    app: AppConfig,
    broker: jetstream::Context,
    consumers: Vec<PullConsumer>,
    observer: sqlx::PgConnection,
    _running: (super::handlers::Host, database::Project, containers::Nats),
}

impl Delivery {
    async fn start(sources: &[PathBuf]) -> anyhow::Result<Self> {
        let Fixture { app, request } = fixture("first", sources, None)?;
        let (db, mut admin) = project().await?;
        let user = identity::platform_principal_id(&mut admin, WORKFLOW_USER_NAME).await?;
        allow_device(&mut admin, &app).await?;
        let (server, broker) = nats().await?;
        let target =
            wamn_registry::Triple::new(app.org.clone(), app.env.clone(), app.project.clone());
        let one = std::num::NonZeroU32::MIN;
        broker
            .create_stream(wamn_broker::events::source_stream_config(
                &target, one, None,
            ))
            .await?;
        let stream = jetstream::stream::Config {
            duplicate_window: Duration::from_millis(100),
            ..wamn_broker::events::topic_stream_config(&target, one, None)
        };
        let topics = stream.name.clone();
        broker.create_stream(stream).await?;
        let topic = TOPIC.parse()?;
        let filter = wamn_event::filter_subject(&app.org, &app.project, &app.env, &topic);
        let mut consumers = Vec::new();
        for subscription in subscriptions(&app).filter(|sub| *sub.topic == topic) {
            super::Consumer {
                context: Arc::new(broker.clone()),
                stream: topics.clone(),
                name: subscription.name.clone(),
            }
            .ensure_handler(&filter)
            .await?;
            consumers.push(
                broker
                    .get_consumer_from_stream(&subscription.name, &topics)
                    .await?,
            );
        }
        assert_eq!(consumers.len(), sources.len());
        let host = host(&db, server.url(), &broker, &app, user, HELD_BYTES).await?;
        host.start(request).await?;
        let observer = database::observer(&db.postgres, &db.database).await?;
        Ok(Self {
            app,
            broker,
            consumers,
            observer,
            _running: (host, db, server),
        })
    }

    async fn settled(&self, sequence: u64) -> anyhow::Result<()> {
        for consumer in &self.consumers {
            settled(consumer, sequence).await?;
        }
        Ok(())
    }
}

fn reading(frame: &str) -> String {
    json!({"frame": frame, "captured_at": "2026-12-26T09:00:00Z"}).to_string()
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm, env:WAMN_WORKFLOW_SERVICE_COMPONENT, env:WAMN_INGRESS_COMPONENT, env:WAMN_ROLLBACK_FIXTURE_SOURCE"]
async fn a_repeated_device_message_is_stored_once_with_its_device() -> anyhow::Result<()> {
    let sources = [input("WAMN_ROLLBACK_FIXTURE_SOURCE")?];
    let mut delivery = Box::pin(Delivery::start(&sources)).await?;
    let Delivery { app, broker, .. } = &delivery;
    let first = publish(broker, app, "reading-1", "0", reading("once")).await?;
    // The stream stores the message ID again after its duplicate window.
    let again = tokio::time::timeout(Duration::from_secs(3), async {
        let mut poll = tokio::time::interval(Duration::from_millis(100));
        loop {
            poll.tick().await;
            let sequence = publish(broker, app, "reading-1", "0", reading("once")).await?;
            if sequence > first {
                return anyhow::Ok(sequence);
            }
        }
    })
    .await??;
    delivery.settled(again).await?;
    let rows: Vec<(String, Option<String>, Option<String>, String)> =
        sqlx::query_as("SELECT message_id, app, device, topic FROM inventory.topic_message")
            .fetch_all(&mut delivery.observer)
            .await?;
    assert_eq!(
        rows,
        [("reading-1".into(), None, Some(DEVICE.into()), TOPIC.into())]
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm, env:WAMN_WORKFLOW_SERVICE_COMPONENT, env:WAMN_INGRESS_COMPONENT, env:WAMN_ROLLBACK_FIXTURE_SOURCE"]
async fn a_handler_that_calls_its_device_stops_at_the_depth_limit() -> anyhow::Result<()> {
    let base = input("WAMN_ROLLBACK_FIXTURE_SOURCE")?;
    let repeater = base.with_file_name("edge_repeater");
    let mut delivery = Box::pin(Delivery::start(&[base, repeater])).await?;
    let Delivery { app, broker, .. } = &delivery;
    let subject =
        wamn_registry::name::edge_device_subject(&app.org, &app.project, &app.env, DEVICE);
    let calls = broker.client().subscribe(subject).await?;
    let (send, mut depths) = tokio::sync::mpsc::unbounded_channel();
    let device = tokio::spawn(device(broker.clone(), app.clone(), calls, send));

    // The handler calls the device, and the device publishes for the same handler.
    let first = publish(broker, app, "reading-1", "0", reading("repeat")).await?;
    for expected in 1..=MAX_DEPTH {
        let depth = tokio::time::timeout(CALL_WAIT, depths.recv())
            .await
            .with_context(|| format!("waiting for the call with depth {expected}"))?;
        assert_eq!(depth, Some(expected));
    }
    // The message with the largest depth arrives but starts no handler.
    delivery.settled(first + u64::from(MAX_DEPTH)).await?;
    assert!(!device.is_finished(), "the device stopped");
    assert!(depths.try_recv().is_err(), "a call after the depth limit");
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM inventory.topic_message")
        .fetch_one(&mut delivery.observer)
        .await?;
    assert_eq!(stored, i64::from(MAX_DEPTH));
    Ok(())
}
