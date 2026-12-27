//! Publish topic messages from the prepared guests over HTTP, with real services.

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use async_nats::jetstream::consumer::PullConsumer;
use http_body_util::{BodyExt as _, Full};
use hyper::{Request, body::Bytes, header::HOST};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use wamn_identity_protocol::WORKFLOW_USER_NAME;
use wamn_package::event_topic::EventSource;
use wamn_routes::read_query::encode_read_query;
use wamn_test_infrastructure::{database, identity};

use super::super::handler::subscriptions;
use super::handlers::{fixture, host, input, nats, project, settled, wait_for_pulls};

const RECORD: &str = "/notice/record";
const SEND: &str = "/notice/send";
/// The longest body that the publish call takes.
const LONGEST: usize = 1_000_000;

fn topic(name: &str) -> String {
    format!("platform_fixture.notice.{name}")
}

/// One element for `notice.record`.
fn record(topic: &str, copies: u32, size: usize) -> Value {
    let key = uuid::Uuid::new_v4();
    json!({"request_id": key, "value": {
        "idempotency_key": key, "topic": topic, "body": "b".repeat(size), "copies": copies,
    }})
}

/// One element for `notice.send`.
fn send(topic: &str) -> Value {
    json!({"request_id": uuid::Uuid::new_v4(), "value": {"topic": topic, "body": "b"}})
}

/// Send one request to an application. A drop of the call closes its connection.
async fn exchange(
    routes: SocketAddr,
    app: &str,
    mut request: Request<Full<Bytes>>,
) -> anyhow::Result<Value> {
    request.headers_mut().insert(HOST, app.parse()?);
    let stream = tokio::net::TcpStream::connect(routes).await?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    let answer = async move {
        let response = sender.send_request(request).await?;
        let status = response.status();
        ensure!(status == 200, "{app} answered {status}");
        let body = response.into_body().collect().await?.to_bytes();
        Ok(serde_json::from_slice(&body)?)
    };
    futures_util::future::join(answer, connection).await.0
}

fn post(path: &str, elements: &[Value]) -> anyhow::Result<Request<Full<Bytes>>> {
    Ok(Request::post(path).body(serde_json::to_vec(elements)?.into())?)
}

/// The declared error code of an answer to one element, if any.
fn code(answer: &Value) -> anyhow::Result<Option<String>> {
    let code = answer[0]["error"]["code"].as_str().map(String::from);
    ensure!(
        code.is_some() || answer[0]["value"].is_object(),
        "an answer has no result"
    );
    Ok(code)
}

/// Post one element and return its declared error code, if any.
async fn publish(
    routes: SocketAddr,
    app: &str,
    path: &str,
    element: Value,
) -> anyhow::Result<Option<String>> {
    code(&exchange(routes, app, post(path, &[element])?).await?)
}

async fn until(
    what: &str,
    mut check: impl AsyncFnMut() -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(60), async {
        let mut poll = tokio::time::interval(Duration::from_millis(50));
        while !check().await? {
            poll.tick().await;
        }
        anyhow::Ok(())
    })
    .await
    .with_context(|| format!("waiting until {what}"))?
}

/// Whether a statement waits for the lock of another transaction.
async fn statement_waits(admin: &mut sqlx::PgConnection) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM pg_stat_activity
         WHERE datname = current_database() AND wait_event_type = 'Lock')",
    )
    .fetch_one(admin)
    .await?)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm, env:WAMN_WORKFLOW_SERVICE_COMPONENT, env:WAMN_INGRESS_COMPONENT, env:WAMN_ROLLBACK_FIXTURE_SOURCE"]
async fn operations_publish_topic_messages() -> anyhow::Result<()> {
    let base = input("WAMN_ROLLBACK_FIXTURE_SOURCE")?;
    let sources = [
        base.clone(),
        base.with_file_name("platform_fixture_overlay"),
    ];
    let first = fixture("first", &sources[..1], None)?;
    let second = fixture("second", &sources, Some("platform-fixture:notice/send"))?;
    let app = first.app;
    let (db, mut admin) = project().await?;
    let mut observer = database::observer(&db.postgres, &db.database).await?;
    let user = identity::platform_principal_id(&mut admin, WORKFLOW_USER_NAME).await?;
    let (server, broker) = nats().await?;
    let target = wamn_registry::Triple::new(app.org.clone(), app.env.clone(), app.project.clone());
    broker
        .create_stream(wamn_broker::events::source_stream_config(
            &target,
            NonZeroU32::MIN,
            None,
        ))
        .await?;
    let mut stream = broker
        .create_stream(wamn_broker::events::topic_stream_config(
            &target,
            NonZeroU32::MIN,
            None,
        ))
        .await?;
    // The host holds the messages of one full transaction and one more message.
    let host = host(&db, server.url(), &broker, &app, user, 5 << 20).await?;
    for request in [first.request, second.request] {
        host.start(request).await?;
    }
    let receive = subscriptions(&app)
        .find(|sub| matches!(sub.topic.source, EventSource::Topic(_)))
        .context("notice subscription")?;
    let topics = stream.cached_info().config.name.clone();
    wait_for_pulls(&broker, &topics, &receive.name, 2).await?;
    let routes = host.routes;

    // Both applications have the package. The overlay calls the command of its base.
    for (app, path, element) in [
        ("first", RECORD, record(&topic("shared"), 1, 1)),
        ("second", RECORD, record(&topic("shared"), 1, 1)),
        ("first", SEND, send(&topic("direct"))),
        (
            "second",
            "/overlay/notice/record",
            record(&topic("overlay"), 1, 1),
        ),
    ] {
        assert_eq!(publish(routes, app, path, element).await?, None, "{path}");
    }
    let refused = topic("refused");
    for (app, path, element, code) in [
        (
            "second",
            "/overlay/notice/record",
            record("wamn_issue_tracker.notice.refused", 1, 1),
            "invalid_topic",
        ),
        (
            "first",
            RECORD,
            record(&refused, 1, LONGEST + 1),
            "too_large",
        ),
        // The transaction rolls back with four queued messages.
        ("first", RECORD, record(&refused, 5, LONGEST), "too_large"),
    ] {
        let answer = publish(routes, app, path, element).await?;
        assert_eq!(answer.as_deref(), Some(code), "{app}{path}");
    }
    // The second application declares this operation as a read, and a read has a GET route.
    let query = encode_read_query(send(&refused).as_object().context("read element")?);
    let read = Request::get(format!("{SEND}?{query}")).body(Full::default())?;
    let answer = exchange(routes, "second", read).await?;
    assert_eq!(code(&answer)?.as_deref(), Some("read_operation"));

    // PostgreSQL refuses this row at COMMIT, after the publish call succeeded.
    database::execute(
        &mut admin,
        "CREATE TABLE inventory.known_message (message_id text PRIMARY KEY);
         ALTER TABLE inventory.counter_event ADD CONSTRAINT refuse
            FOREIGN KEY (message_id) REFERENCES inventory.known_message
            DEFERRABLE INITIALLY DEFERRED NOT VALID",
    )
    .await?;
    let answer = publish(routes, "first", RECORD, record(&refused, 1, 1)).await?;
    assert_eq!(answer.as_deref(), Some("internal_error"));
    database::execute(
        &mut admin,
        "ALTER TABLE inventory.counter_event DROP CONSTRAINT refuse;
         ALTER TABLE inventory.counter_event ADD CONSTRAINT one_key UNIQUE (message_id)",
    )
    .await?;

    until("the handler stored the first messages", async || {
        Ok(rows(&mut observer).await?.len() == 4)
    })
    .await?;
    server.pause().await?;
    // The first element commits. The second one waits for the key of an open transaction.
    let committed = record(&topic("cancelled"), 1, 1);
    let waiting = record(&refused, 1, 1);
    let mut other = db.admin().await?;
    let mut holder = sqlx::Connection::begin(&mut other).await?;
    sqlx::query("INSERT INTO inventory.counter_event (message_id) VALUES ($1)")
        .bind(waiting["request_id"].as_str())
        .execute(&mut *holder)
        .await?;
    let request = post(RECORD, &[committed, waiting])?;
    let request = tokio::spawn(exchange(routes, "first", request));
    until("the second element waits", async || {
        statement_waits(&mut admin).await
    })
    .await?;
    request.abort();
    assert!(request.await.is_err_and(|error| error.is_cancelled()));
    // The guest pool has one connection. This request gets it because the host dropped
    // the cancelled request. The statement of that request still waits in PostgreSQL.
    let answer = publish(routes, "first", RECORD, record(&topic("paused"), 1, 1)).await?;
    assert_eq!(answer, None);
    assert!(statement_waits(&mut admin).await?);
    holder.rollback().await?;

    let answer = publish(routes, "first", RECORD, record(&topic("held"), 4, LONGEST)).await?;
    assert_eq!(answer, None);
    let more = record(&topic("more"), 2, LONGEST);
    let answer = publish(routes, "first", RECORD, more.clone()).await?;
    assert_eq!(answer.as_deref(), Some("unavailable"));
    server.unpause().await?;
    until("the host sent the held messages", async || {
        let answer = publish(routes, "first", RECORD, more.clone()).await?;
        ensure!(answer.is_none() || answer.as_deref() == Some("unavailable"));
        Ok(answer.is_none())
    })
    .await?;

    let expected = [
        ("first", "cancelled", 1),
        ("first", "direct", 1),
        ("first", "held", 4),
        ("first", "more", 2),
        ("first", "paused", 1),
        ("first", "shared", 1),
        ("second", "overlay", 1),
        ("second", "shared", 1),
    ]
    .map(|(app, name, count)| (app.to_owned(), topic(name), count));
    let total = expected.iter().map(|(_, _, count)| count).sum::<i64>();
    until("the handler stored each message", async || {
        let stored = rows(&mut observer).await?;
        Ok(stored.iter().map(|(_, _, count)| count).sum::<i64>() >= total)
    })
    .await?;
    let last = stream.info().await?.state.last_sequence;
    assert_eq!(last, u64::try_from(total)?);
    let consumer: PullConsumer = broker
        .get_consumer_from_stream(&receive.name, &topics)
        .await?;
    assert_eq!(settled(&consumer, last).await?, last);
    assert_eq!(rows(&mut observer).await?, expected);
    Ok(())
}

/// The number of stored messages for each application and topic.
async fn rows(observer: &mut sqlx::PgConnection) -> anyhow::Result<Vec<(String, String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT app, topic, count(*) FROM inventory.topic_message GROUP BY 1, 2 ORDER BY 1, 2",
    )
    .fetch_all(observer)
    .await?)
}
