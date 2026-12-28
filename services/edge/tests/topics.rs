//! Topic messages of a device, from the serial frame to the stream of the project.
#[path = "support/commands.rs"]
mod commands;
#[allow(dead_code, reason = "the forward test uses the rest")]
#[path = "support/platform.rs"]
mod platform;
mod support;
use commands::output;

use async_nats::jetstream::{self, message::StreamMessage, stream::Stream};
use async_nats::{ConnectOptions, HeaderMap, RequestErrorKind};
use futures_util::StreamExt as _;
use serde_json::{Value, json};
use std::io::Write as _;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use support::{
    ENV, Edge, OFFLINE, ORG, PROJECT, ROLE, copy_bundle, login, pseudo_terminal, write_config,
};
use testcontainers::{
    ContainerAsync, GenericImage, ImageExt as _, core::WaitFor, runners::AsyncRunner as _,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use wamn_event::{DEPTH_HEADER, TopicSource, topic_subject};
use wamn_plugin::ATTEMPT_LIMIT;
use wamn_registry::Triple;
use wamn_routes::edge_call as wire;
use wamn_test_infrastructure::containers::{pinned_image, publish_on_loopback};

/// The topic that `reading.publish` uses.
const TOPIC: &str = "edge_device.reading.captured";
const MESSAGE_ID: &str = "Nats-Msg-Id";

/// The network between the edge and NATS.
#[derive(Clone, Copy, PartialEq)]
enum Link {
    Up,
    /// NATS receives the data of the edge. Its answers do not arrive.
    Silent,
    Down,
}

async fn relay(listener: TcpListener, server: SocketAddr, link: watch::Receiver<Link>) {
    loop {
        let (edge, _) = listener.accept().await.expect("accept the edge");
        if *link.borrow() != Link::Down {
            // An error ends the connection. The edge then connects again.
            tokio::spawn(carry(edge, server, link.clone()));
        }
    }
}

async fn carry(
    mut edge: TcpStream,
    server: SocketAddr,
    mut link: watch::Receiver<Link>,
) -> std::io::Result<()> {
    let mut server = TcpStream::connect(server).await?;
    let (mut from_edge, mut to_edge) = edge.split();
    let (mut from_server, mut to_server) = server.split();
    let mut answers = link.clone();
    let answer = async {
        let mut buffer = vec![0; 8192];
        loop {
            let size = from_server.read(&mut buffer).await?;
            if size == 0 || answers.wait_for(|link| *link == Link::Up).await.is_err() {
                return Ok(());
            }
            to_edge.write_all(&buffer[..size]).await?;
        }
    };
    tokio::select! {
        sent = tokio::io::copy(&mut from_edge, &mut to_server) => sent.map(drop),
        answered = answer => answered,
        _ = link.wait_for(|link| *link == Link::Down) => Ok(()),
    }
}

/// A NATS server with the topic stream of the project and a link to the edge.
struct Project {
    _server: ContainerAsync<GenericImage>,
    _private: tempfile::TempDir,
    /// A login that reads the topics and calls the device.
    client: async_nats::Client,
    stream: Stream,
    /// The link starts down.
    link: watch::Sender<Link>,
    /// The `[platform]` section of the edge.
    config: String,
    creds: PathBuf,
    other: PathBuf,
}

impl Project {
    async fn new(max_reconnect_wait_seconds: u32) -> anyhow::Result<Self> {
        let private = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let mut creds = tempfile::NamedTempFile::new_in(private.path())?;
        let mut other = tempfile::NamedTempFile::new_in(private.path())?;
        let environment = login::environment(creds.as_file_mut(), other.as_file_mut())?;
        let other = other.into_temp_path().keep()?;
        let creds = creds.into_temp_path().keep()?;
        let (ca, server, key) = platform::certificates();
        let ca_file = private.path().join("ca.pem");
        std::fs::write(&ca_file, ca.pem())?;
        let config = format!(
            r#"{}
resolver {{ type: full, dir: "/tmp/accounts" }}
jetstream {{ store_dir: "/tmp/jetstream" }}
websocket {{
    port: 8080
    tls {{ cert_file: "/tmp/server.crt", key_file: "/tmp/server.key" }}
}}
"#,
            environment.operator_include
        );
        let values: Value =
            serde_saphyr::from_str(include_str!("../../../deploy/charts/platform/values.yaml"))?;
        let image = pinned_image(
            values["nats"]["container"]["image"]["fullImageName"]
                .as_str()
                .unwrap(),
        )?
        .with_wait_for(WaitFor::message_on_stderr("Server is ready"));
        let container = publish_on_loopback(image, 8080)
            .with_copy_to("/tmp/server.crt", server.pem().into_bytes())
            .with_copy_to("/tmp/server.key", key.serialize_pem().into_bytes())
            .with_copy_to("/tmp/server.conf", config.into_bytes())
            .with_copy_to(
                format!("/tmp/accounts/{}.jwt", environment.account),
                environment.account_jwt.into_bytes(),
            )
            .with_cmd(["-c", "/tmp/server.conf"])
            .start()
            .await?;
        let server = SocketAddr::from(([127, 0, 0, 1], container.get_host_port_ipv4(8080).await?));
        // The test binary links more than one rustls provider, so it names one.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let client = ConnectOptions::with_credentials(&environment.observer)?
            .add_root_certificates(ca_file.clone())
            .connect(format!("wss://{server}"))
            .await?;

        let target = Triple::new(ORG.parse()?, ENV.parse()?, PROJECT.parse()?);
        let stream = jetstream::new(client.clone())
            .create_stream(wamn_broker::events::topic_stream_config(
                &target,
                std::num::NonZeroU32::MIN,
                Some(std::time::Duration::from_hours(168)),
            ))
            .await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let config = format!(
            r#"
[platform]
url = "wss://{}"
creds_file = "{}"
ca_file = "{}"
role = "admin"
max_reconnect_wait_seconds = {max_reconnect_wait_seconds}
"#,
            listener.local_addr()?,
            creds.display(),
            ca_file.display()
        );
        let (link, state) = watch::channel(Link::Down);
        tokio::spawn(relay(listener, server, state));
        Ok(Self {
            _server: container,
            _private: private,
            client,
            stream,
            link,
            config,
            creds,
            other,
        })
    }

    /// Call `reading.publish` on the device when the edge serves calls.
    async fn call(&self, headers: HeaderMap, body: &Value) -> Value {
        let answer = tokio::time::timeout(support::STEP, async {
            loop {
                let (headers, body) = (headers.clone(), body.to_string().into());
                match self
                    .client
                    .request_with_headers(login::SUBJECT, headers, body)
                    .await
                {
                    Err(error) if error.kind() == RequestErrorKind::NoResponders => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    answer => return answer.expect("call the device"),
                }
            }
        })
        .await
        .expect("the device does not serve calls");
        serde_json::from_slice(&answer.payload).unwrap()
    }

    /// Wait for one message of the stream.
    async fn message(&self, sequence: u64) -> StreamMessage {
        tokio::time::timeout(support::STEP, async {
            loop {
                if let Ok(message) = self.stream.get_raw_message(sequence).await {
                    return message;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the message did not arrive")
    }

    async fn stored(&mut self) -> u64 {
        self.stream.info().await.unwrap().state.messages
    }
}

fn configure(directory: &Path, device: &Path, connections: &str) -> PathBuf {
    write_config(directory, copy_bundle(directory), device, ROLE, connections)
}

/// The device loop publishes each frame from the next start of the edge.
fn publish_frames(config: &Path) {
    let text = std::fs::read_to_string(config).unwrap();
    let text = text.replace(support::ATTACHMENT, "reading-publish-http");
    std::fs::write(config, text).unwrap();
}

fn subject(device: &str) -> String {
    topic_subject(
        &ORG.parse().unwrap(),
        &PROJECT.parse().unwrap(),
        &ENV.parse().unwrap(),
        &TopicSource::Device(device.parse().unwrap()),
        &TOPIC.parse().unwrap(),
    )
}

fn has_frame(message: &StreamMessage, frame: &str) -> bool {
    let body: Value = serde_json::from_slice(&message.payload).unwrap();
    body["frame"] == frame && body["captured_at"].is_string()
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).expect("a missing header").as_str()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires: docker"]
async fn a_direct_message_arrives_once_or_fails_at_once() {
    let mut project = Project::new(1).await.unwrap();
    project.link.send_replace(Link::Up);
    let dir = tempfile::tempdir().unwrap();
    let (mut input, device) = pseudo_terminal();
    let connections = format!("{OFFLINE}{}", project.config);
    let config = configure(dir.path(), &device, &connections);
    publish_frames(&config);
    let mut edge = Edge::start(&config).await;
    edge.wait_for(|status| status["platform"]["up"] == true)
        .await;

    input.write_all(b"first\n").unwrap();
    let first = project.message(1).await;
    let subject = subject("scale");
    assert_eq!(first.subject.as_str(), subject);
    assert!(has_frame(&first, "first"));
    assert_eq!(header(&first.headers, DEPTH_HEADER), "0");
    let id: uuid::Uuid = header(&first.headers, MESSAGE_ID).parse().unwrap();
    assert_eq!(id.get_version_num(), 7);

    // A platform call gives its depth and its trace to the message.
    let trace = "0af7651916cd43dd8448eb211c80319c";
    let mut headers = HeaderMap::new();
    headers.insert(wire::METHOD, "POST");
    headers.insert(wire::PATH, "/reading/publish");
    headers.insert(wire::USER, support::PRINCIPAL);
    headers.insert(wire::REMAINING_MS, "30000");
    headers.insert(wire::TRACEPARENT, format!("00-{trace}-b7ad6b7169203331-01"));
    headers.insert(DEPTH_HEADER, "7");
    let call = json!([{"request_id": "call", "value": {
        "frame": "called", "captured_at": "2026-12-26T09:00:00Z"
    }}]);
    let answer = project.call(headers, &call).await;
    assert!(answer[0]["value"]["published"].as_bool().unwrap());
    let called = project.message(2).await;
    assert_eq!(header(&called.headers, DEPTH_HEADER), "7");
    assert!(header(&called.headers, wire::TRACEPARENT).contains(trace));

    project.link.send_replace(Link::Down);
    let status = edge
        .wait_for(|status| status["platform"]["up"] == false)
        .await;
    assert_eq!(status["device"]["failed_calls"], 0);
    let started = Instant::now();
    input.write_all(b"lost\n").unwrap();
    edge.wait_for(|status| status["device"]["failed_calls"] == 1)
        .await;
    // The publish does not wait for an acknowledgement.
    assert!(started.elapsed() + Duration::from_millis(250) < ATTEMPT_LIMIT);
    project.link.send_replace(Link::Up);
    edge.wait_for(|status| status["platform"]["up"] == true)
        .await;
    // The client sends in order, so a late message would arrive before this one.
    input.write_all(b"after\n").unwrap();
    assert!(has_frame(&project.message(3).await, "after"));
    assert_eq!(project.stored().await, 3);
    edge.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires: docker"]
async fn stored_messages_survive_a_restart_and_arrive_when_the_link_returns() {
    let mut project = Project::new(30).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (mut server, _token) = platform::Platform::new(dir.path()).await;
    let (mut input, device) = pseudo_terminal();
    let connections = format!(
        "{}{}store_and_forward = true\nretry_wait_seconds = 30\n",
        server.config, project.config
    );
    let config = configure(dir.path(), &device, &connections);
    // Store one HTTP request beside the topic messages.
    let mut edge = Edge::start(&config).await;
    input.write_all(b"posted\n").unwrap();
    edge.wait_for(|status| status["connections"]["readings"]["waiting"] == 1)
        .await;
    edge.kill();

    publish_frames(&config);
    let mut edge = Edge::start(&config).await;
    input.write_all(b"first\nsecond\n").unwrap();
    let status = edge
        .wait_for(|status| status["platform"]["topics"]["waiting"] == 2)
        .await;
    assert!(status["platform"]["last_success"].is_null());
    assert!(status["platform"]["topics"]["oldest"].is_string());
    assert_eq!(status["device"]["failed_calls"], 0);
    edge.kill();

    let list = std::process::Command::new(env!("CARGO_BIN_EXE_wamn-edge"))
        .arg("--config")
        .arg(&config)
        .args(["requests", "list"])
        .output()
        .unwrap();
    assert!(list.status.success());
    let list = String::from_utf8(list.stdout).unwrap();
    for frame in ["posted", "first", "second"] {
        assert!(!list.contains(frame), "the list shows a body");
    }
    let rows: Vec<Vec<_>> = list
        .lines()
        .skip(1)
        .map(|row| row.split('\t').collect())
        .collect();
    let columns: Vec<_> = rows
        .iter()
        .map(|row| (row[1], row[2], row[3], row[5]))
        .collect();
    let path = subject("scale");
    assert_eq!(columns[1..], [("", "publish", path.as_str(), "0"); 2]);
    assert_eq!((columns[0].0, columns[0].3), ("readings", "0"));

    let mut edge = Edge::start(&config).await;
    edge.wait_for(|status| {
        status["platform"]["last_error"].is_string() && status["platform"]["topics"]["waiting"] == 2
    })
    .await;
    let failed = Instant::now();
    server.start();
    project.link.send_replace(Link::Up);
    let posted = server.next().await;
    assert!(posted.path.ends_with("/counter/create"));
    assert!(matches!(posted.body[0]["label"].as_str(), Some("posted")));
    posted.accept();
    let status = edge
        .wait_for(|status| {
            status["platform"]["topics"]["waiting"] == 0
                && status["connections"]["readings"]["waiting"] == 0
        })
        .await;
    // The sender does not wait for the 30 seconds of retry_wait_seconds.
    assert!(failed.elapsed() < Duration::from_secs(25));
    assert!(status["platform"]["topics"]["oldest"].is_null());
    assert!(has_frame(&project.message(1).await, "first"));
    assert!(has_frame(&project.message(2).await, "second"));
    assert_eq!(project.stored().await, 2);
    edge.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires: docker"]
async fn a_lost_acknowledgement_repeats_the_same_message_id() {
    let mut project = Project::new(1).await.unwrap();
    project.link.send_replace(Link::Up);
    let dir = tempfile::tempdir().unwrap();
    let (mut input, device) = pseudo_terminal();
    let connections = format!(
        "{OFFLINE}{}store_and_forward = true\nretry_wait_seconds = 1\n",
        project.config
    );
    let config = configure(dir.path(), &device, &connections);
    publish_frames(&config);
    let mut edge = Edge::start(&config).await;
    edge.wait_for(|status| status["platform"]["up"] == true)
        .await;
    // A subscriber sees each attempt. The stream drops a repeated message ID.
    let client = &project.client;
    let mut attempts = client.subscribe("topic.>").await.unwrap();
    client.flush().await.unwrap();
    let mut attempt = async || {
        let message = tokio::time::timeout(support::STEP, attempts.next())
            .await
            .expect("no attempt")
            .unwrap();
        header(&message.headers.unwrap(), MESSAGE_ID).to_owned()
    };

    project.link.send_replace(Link::Silent);
    input.write_all(b"once\n").unwrap();
    let first = attempt().await;
    project.message(1).await;
    project.link.send_replace(Link::Down);
    edge.wait_for(|status| status["platform"]["up"] == false)
        .await;
    project.link.send_replace(Link::Up);
    assert_eq!(attempt().await, first);
    let status = edge
        .wait_for(|status| status["platform"]["topics"]["waiting"] == 0)
        .await;
    assert_eq!(status["platform"]["topics"]["failed"], 0);
    assert_eq!(project.stored().await, 1);
    edge.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires: docker"]
async fn failed_messages_can_be_retried_and_deleted_live_and_stopped() {
    let mut project = Project::new(1).await.unwrap();
    let js = jetstream::new(project.client.clone());
    let normal = &project.stream.cached_info().config;
    let mut small = normal.clone();
    small.max_message_size = 1;
    js.update_stream(&small).await.unwrap();
    project.link.send_replace(Link::Up);
    let dir = tempfile::tempdir().unwrap();
    let (mut input, device) = pseudo_terminal();
    let settings = format!(
        "{OFFLINE}{}store_and_forward = true\nmax_attempts = 1\nretry_wait_seconds = 1\n",
        project.config
    );
    let config = configure(dir.path(), &device, &settings);
    publish_frames(&config);
    let mut edge = Edge::start(&config).await;
    edge.wait_for(|s| s["platform"]["up"] == true).await;
    input
        .write_all(b"live\nremove\nstopped\ndiscard\n")
        .unwrap();
    edge.wait_for(|s| s["platform"]["topics"]["failed"] == 4)
        .await;
    js.update_stream(normal).await.unwrap();
    let list = output(&config, &["requests", "list", "--failed"]);
    let mut ids = list
        .lines()
        .skip(1)
        .map(|line| line.split_once('\t').unwrap().0);
    output(&config, &["requests", "retry", ids.next().unwrap()]);
    output(&config, &["requests", "delete", ids.next().unwrap()]);
    assert!(has_frame(&project.message(1).await, "live"));
    edge.stop().await;
    output(&config, &["requests", "delete", ids.nth(1).unwrap()]);
    output(&config, &["requests", "retry", "--all"]);
    let mut edge = Edge::start(&config).await;
    assert!(has_frame(&project.message(2).await, "stopped"));
    let status = edge
        .wait_for(|s| s["platform"]["topics"]["waiting"] == 0)
        .await;
    assert_eq!(status["platform"]["topics"]["failed"], 0);
    assert_eq!(project.stored().await, 2);
    edge.stop().await;
}

async fn saved_message_id(directory: &Path) -> String {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(directory.join("edge.db"))
        .read_only(true);
    let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
    let saved: String =
        sqlx::query_scalar("SELECT headers FROM pending_request WHERE connection IS NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    pool.close().await;
    let headers: Vec<(String, String)> = serde_json::from_str(&saved).unwrap();
    headers
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(MESSAGE_ID))
        .unwrap()
        .1
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires: docker"]
async fn only_the_original_device_can_send_its_stored_message() {
    let mut project = Project::new(300).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (mut input, device) = pseudo_terminal();
    let settings = format!(
        "{OFFLINE}{}store_and_forward = true\nretry_wait_seconds = 1\nmax_retry_wait_seconds = 1\n",
        project.config
    );
    let config = configure(dir.path(), &device, &settings);
    publish_frames(&config);
    let original = std::fs::read_to_string(&config).unwrap();
    let other = original
        .replace(
            project.creds.to_str().unwrap(),
            project.other.to_str().unwrap(),
        )
        .replace("wait_seconds = 1", "wait_seconds = 300");
    let mut sequence = 0;
    for attempts in [1, 2] {
        project.link.send_replace(Link::Down);
        let mut edge = Edge::start(&config).await;
        input.write_all(b"original\n").unwrap();
        edge.wait_for(|s| s["platform"]["topics"]["waiting"] == 1)
            .await;
        edge.stop().await;
        let id = saved_message_id(dir.path()).await;

        std::fs::write(&config, format!("{other}\nmax_attempts = {attempts}\n")).unwrap();
        let mut edge = Edge::start(&config).await;
        let failed = attempts == 1;
        let status = edge
            .wait_for(|s| {
                let topics = &s["platform"]["topics"];
                topics["last_error"].is_string() && topics["failed"] == u32::from(failed)
            })
            .await;
        assert_eq!(status["platform"]["topics"]["waiting"], u32::from(!failed));
        let list = output(&config, &["requests", "list"]);
        let row: Vec<_> = list.lines().nth(1).unwrap().split('\t').collect();
        assert_eq!(row[3], subject("scale"));
        assert_eq!(row[5], "1");
        project.link.send_replace(Link::Up);
        edge.wait_for(|s| s["platform"]["up"] == true).await;
        input.write_all(b"other\n").unwrap();
        sequence += 1;
        let message = project.message(sequence).await;
        assert_eq!(message.subject.as_str(), subject("meter"));
        assert!(has_frame(&message, "other"));
        edge.wait_for(|s| s["platform"]["topics"]["waiting"] == u32::from(!failed))
            .await;
        edge.stop().await;
        assert_eq!(project.stored().await, sequence);

        // The original settings cap the long retry delay at one second.
        std::fs::write(&config, &original).unwrap();
        let mut edge = Edge::start(&config).await;
        if failed {
            output(&config, &["requests", "retry", row[0]]);
        }
        sequence += 1;
        let message = project.message(sequence).await;
        assert_eq!(message.subject.as_str(), subject("scale"));
        assert!(has_frame(&message, "original"));
        assert_eq!(header(&message.headers, MESSAGE_ID), id);
        edge.wait_for(|s| s["platform"]["topics"]["waiting"] == 0)
            .await;
        edge.stop().await;
    }
}
