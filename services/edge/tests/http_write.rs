//! Calls through a real device subscription.
#![expect(
    clippy::manual_assert_eq,
    reason = "assertion failures must not print device bytes or response bodies"
)]
#[path = "support/login.rs"]
mod login;
#[path = "support/nats.rs"]
mod nats;
use nats::{Broker, request};
#[path = "support/platform.rs"]
mod platform;
#[path = "support/pty.rs"]
mod pty;
use std::path::Path;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::Request;
use serde_json::{Value, json};
use wamn_digest::{Digest, bytes_sha256, canonical_json_bytes};
use wamn_edge_document::edge_bundle::{BUNDLE_FILE_NAME, EdgeBundle};
use wamn_edge_document::{RELEASE_MANIFEST_FILE_NAME, ServingManifest};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/edge-device");
fn copy_bundle(directory: &Path, read_only_printer: bool) -> Digest {
    for entry in std::fs::read_dir(FIXTURE).expect("read the fixture directory") {
        let entry = entry.expect("read a fixture entry");
        std::fs::copy(entry.path(), directory.join(entry.file_name()))
            .expect("copy a fixture file");
    }

    let manifest_path = directory.join(RELEASE_MANIFEST_FILE_NAME);
    let bytes = std::fs::read(&manifest_path).expect("read the copied manifest");
    let mut manifest: ServingManifest = serde_json::from_slice(&bytes).expect("parse the manifest");
    if !read_only_printer {
        return bytes_sha256(&std::fs::read(directory.join(BUNDLE_FILE_NAME)).unwrap());
    }
    manifest.components = std::mem::take(&mut manifest.components)
        .into_iter()
        .map(|mut component| {
            for connection in &mut component.descriptor.connections {
                if connection
                    .store_alias
                    .name()
                    .is_some_and(|name| name.as_str() == "printer")
                {
                    connection.mode = wamn_package::ConnectionMode::Read;
                }
            }
            component
        })
        .collect();
    let manifest = manifest.canonical_bytes();
    std::fs::write(manifest_path, &manifest).expect("write the read-only manifest");

    let bundle_path = directory.join(BUNDLE_FILE_NAME);
    let bytes = std::fs::read(&bundle_path).expect("read the copied bundle");
    let mut bundle: EdgeBundle = serde_json::from_slice(&bytes).expect("parse the bundle");
    bundle.manifest = bytes_sha256(&manifest);

    let bundle = canonical_json_bytes(&json!(bundle));
    std::fs::write(bundle_path, &bundle).expect("write the read-only bundle");
    bytes_sha256(&bundle)
}

const DEVICES: &str = include_str!("support/devices.toml");

fn edge_config(directory: &Path, connections: &str, devices: &str) -> wamn_edge::EdgeConfig {
    configure(
        directory,
        connections,
        devices,
        copy_bundle(directory, false),
    )
}

fn configure(
    directory: &Path,
    connections: &str,
    devices: &str,
    digest: Digest,
) -> wamn_edge::EdgeConfig {
    let config = directory.join("edge.toml");
    std::fs::write(
        &config,
        format!(
            r#"
[target]
org = "org-a"
project = "plant"
env = "edge"

[release]
dir = "{dir}"
digest = "{digest}"

[store]
db = "{db}"

{devices}
{}
"#,
            connections,
            dir = directory.display(),
            db = directory.join("edge.db").display(),
        ),
    )
    .expect("write the edge configuration");
    wamn_edge::EdgeConfig::load(&config).expect("read edge configuration")
}

async fn invoke(client: &async_nats::Client, path: &str, id: &str, value: Value) -> Value {
    request(client, path, json!([{"request_id":id,"value":value}]), 200).await
}
async fn ask(client: &async_nats::Client, id: &str) -> Value {
    invoke(client, "counter/ask", id, json!({"id":"one"})).await
}

#[tokio::test]
#[ignore = "requires: WAMN_NATIVE_C_NATS_BIN"]
async fn counter_ask_sends_no_authorization_to_local_http() {
    let mut broker = Broker::new().await;
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let connections = format!(
        r#"
[connection.platform]
type = "http"
url = "http://{0}/local"
[connection.readings]
type = "http"
url = "http://{0}/local"
"#,
        listener.local_addr().unwrap()
    );
    let edge = wamn_edge::serve(edge_config(
        directory.path(),
        &format!("{}{}", connections, broker.config),
        DEVICES,
    ))
    .await
    .unwrap();
    broker.ready(1).await;
    let client = broker.client.clone();
    let server = async |path: &'static str| {
        let (tcp, _) = listener.accept().await.unwrap();
        let service =
            hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| async move {
                assert_eq!(request.uri(), path);
                assert!(!request.headers().contains_key("authorization"));
                Ok::<_, std::convert::Infallible>(hyper::Response::new(Full::new(
                    Bytes::from_static(br#"[{"value":{"label":"local"}}]"#),
                )))
            });
        hyper::server::conn::http1::Builder::new()
            .keep_alive(false)
            .serve_connection(hyper_util::rt::TokioIo::new(tcp), service)
            .await
            .unwrap();
    };
    let (answer, ()) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(
            ask(&client, "local"),
            server("/local/counter/get?id=%22one%22")
        )
    })
    .await
    .unwrap();
    assert_eq!(answer[0]["value"]["label"], "local");

    // The same 200 response is a rejection for the POST, which requires 202.
    let post = async || {
        invoke(
            &client,
            "reading/send",
            "direct",
            json!({"frame":"test","captured_at":"2026-11-30T00:00:00.000000Z"}),
        )
        .await
    };
    let (answer, ()) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(post(), server("/local/counter/create"))
    })
    .await
    .unwrap();
    assert_eq!(answer[0]["error"]["code"], "outcome-unknown");
    assert!(post().await == answer);
    assert_eq!(
        listener.into_std().unwrap().accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(client);
    edge.stop().await.unwrap();
}

#[tokio::test]
#[ignore = "requires: WAMN_NATIVE_C_NATS_BIN"]
async fn platform_writes_replay_once_and_questions_call_the_platform_directly() {
    let mut broker = Broker::new().await;
    let directory = tempfile::tempdir().expect("create the edge run directory");
    let (mut server, _token) = platform::Platform::new(directory.path()).await;
    let task = server.start();
    let edge = wamn_edge::serve(edge_config(
        directory.path(),
        &format!("{}{}", server.config, broker.config),
        DEVICES,
    ))
    .await
    .expect("start the edge");
    broker.ready(1).await;
    let client = broker.client.clone();
    let key = "reading-1";
    let captured_at = "2026-11-30T00:00:00.000000Z";
    let post = async || {
        invoke(
            &client,
            "reading/send",
            key,
            json!({"frame":"12.5 kg","captured_at":captured_at}),
        )
        .await
    };
    let (first, replay) = tokio::time::timeout(Duration::from_secs(30), async {
        (post().await, post().await)
    })
    .await
    .expect("the edge answers both requests");

    let answer = &first[0];
    assert_eq!(answer["request_id"], key);
    assert!(answer.get("value").is_some() && answer.get("error").is_none());
    assert!(replay == first);
    assert_eq!(answer["value"]["status"], 202);
    let call = server.next().await;
    assert_eq!(call.body[0]["request_id"], key);
    call.accept();
    let (answer, ()) = tokio::join!(ask(&client, "question"), async {
        let call = server.next().await;
        assert!(call.authorized);
        assert_eq!(call.path, "/plant/app/api/counter/get?id=%22one%22");
        call.answer(200, json!([{"value":{"label":"result"}}]));
    });
    assert_eq!(answer[0]["value"]["label"], "result");
    task.abort();
    let _ = task.await;
    let error = ask(&client, "offline").await;
    assert!(error[0].get("error").is_some());
    drop(client);
    edge.stop().await.expect("stop the edge");
    assert_no_pending_requests(directory.path()).await;
}

async fn assert_no_pending_requests(directory: &Path) {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(directory.join("edge.db"))
        .read_only(true);
    let store = sqlx::SqlitePool::connect_with(options).await.unwrap();
    let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pending_request)")
        .fetch_one(&store)
        .await
        .unwrap();
    assert!(!pending);
    store.close().await;
}

const DIRECT: &str = r#"
[connection.platform]
type="http"
url="http://127.0.0.1"
[connection.readings]
type="http"
url="http://127.0.0.1"
"#;

#[tokio::test]
async fn a_read_only_device_declaration_refuses_start() {
    let directory = tempfile::tempdir().unwrap();
    let digest = copy_bundle(directory.path(), true);
    let config = configure(directory.path(), DIRECT, DEVICES, digest);
    assert!(wamn_edge::serve(config).await.is_err());
}

#[tokio::test]
#[ignore = "requires: WAMN_NATIVE_C_NATS_BIN"]
async fn label_print_never_saves_or_repeats_a_failed_write() {
    use tokio::{io::AsyncReadExt as _, net::TcpListener};
    let mut broker = Broker::new().await;
    let directory = tempfile::tempdir().unwrap();
    let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let printer = reserved.local_addr().unwrap();
    let devices = DEVICES.replace("127.0.0.1:9100", &printer.to_string());
    let connections = format!("{DIRECT}{}", broker.config);
    let config = edge_config(directory.path(), &connections, &devices);
    let edge = wamn_edge::serve(config).await.unwrap();
    broker.ready(1).await;
    let client = broker.client.clone();
    let print = async |id: &str| invoke(&client, "label/print", id, json!({"text":"label"})).await;
    drop(reserved);
    let failed = print("retry").await;
    assert!(failed[0].get("error").is_some());
    edge.stop().await.unwrap();
    assert_no_pending_requests(directory.path()).await;
    let listener = TcpListener::bind(printer).await.unwrap();
    let start = async || {
        wamn_edge::serve(wamn_edge::EdgeConfig::load(&directory.path().join("edge.toml")).unwrap())
            .await
            .unwrap()
    };
    let edge = start().await;
    broker.ready(1).await;
    let receive = async |reset: bool| {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut label = [0; 5];
        stream.read_exact(&mut label).await.unwrap();
        assert!(&label == b"label");
        if reset {
            #[expect(deprecated, reason = "zero linger sends a reset on close")]
            stream.set_linger(Some(Duration::ZERO)).unwrap();
        }
    };
    let manifest: ServingManifest =
        serde_json::from_str(include_str!("fixtures/edge-device/manifest.json")).unwrap();
    let print_route = manifest
        .attachments
        .values()
        .find(|attachment| attachment.definition["route"]["path"] == "/label/print")
        .unwrap();
    let maximum = print_route.definition["input-schema"]["maxItems"]
        .as_u64()
        .unwrap();
    let oversized = (0..=maximum)
        .map(|i| json!({"request_id":format!("extra-{i}"),"value":{"text":"extra"}}))
        .collect();
    request(&client, "label/print", Value::Array(oversized), 400).await;
    let (answer, ()) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(print("retry"), receive(false))
    })
    .await
    .unwrap();
    assert_eq!(answer[0]["value"]["sent"], true);
    assert!(print("retry").await == answer);
    // Freeze the grace period while the peer reads and resets, even under load.
    let (unknown, ()) =
        with_paused_time(async { tokio::join!(print("lost"), receive(true)) }).await;
    assert_eq!(unknown[0]["error"]["code"], "outcome-unknown");
    assert!(print("lost").await == unknown);
    edge.stop().await.unwrap();
    broker.ready(0).await;
    let edge = start().await;
    broker.ready(1).await;
    assert!(print("lost").await == unknown);
    let conflict = invoke(&client, "label/print", "lost", json!({"text":"changed"})).await;
    assert_eq!(conflict[0]["error"]["code"], "idempotency_conflict");
    edge.stop().await.unwrap();
    assert_eq!(
        listener.into_std().unwrap().accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
#[ignore = "requires: WAMN_NATIVE_C_NATS_BIN"]
async fn two_edges_share_the_login_and_receive_calls_after_reconnect() {
    use tokio::{io::AsyncReadExt as _, net::TcpListener};
    let mut broker = Broker::new().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let devices = DEVICES.replace(
        "127.0.0.1:9100",
        &listener.local_addr().unwrap().to_string(),
    );
    let connections = format!("{DIRECT}{}", broker.config);
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let edge = wamn_edge::serve(edge_config(first.path(), &connections, &devices))
        .await
        .unwrap();
    broker.ready(1).await;
    let other = wamn_edge::serve(edge_config(second.path(), &connections, &devices))
        .await
        .unwrap();
    broker.ready(2).await;
    broker.restart();
    broker.ready(2).await;
    let (answer, ()) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(
            invoke(
                &broker.client,
                "label/print",
                "once",
                json!({"text":"label"})
            ),
            async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut received = Vec::new();
                stream.read_to_end(&mut received).await.unwrap();
                assert!(received == b"label");
            }
        )
    })
    .await
    .unwrap();
    assert_eq!(answer[0]["value"]["sent"], true);
    edge.stop().await.unwrap();
    other.stop().await.unwrap();
    assert_eq!(
        listener.into_std().unwrap().accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
#[ignore = "requires: WAMN_NATIVE_C_NATS_BIN"]
async fn edge_stops_while_the_platform_is_disconnected() {
    let mut broker = Broker::new().await;
    let directory = tempfile::tempdir().unwrap();
    let connections = format!("{DIRECT}{}", broker.config);
    let edge = wamn_edge::serve(edge_config(directory.path(), &connections, DEVICES))
        .await
        .unwrap();
    broker.ready(1).await;
    drop(broker);

    let db = directory.path().join("edge.db");
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let status = wamn_edge::read_status(&db).await.unwrap();
            let platform = &status["platform"];
            if platform["last_success"].is_string() && platform["up"] == false {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        edge.stop().await.unwrap();
    })
    .await
    .expect("edge should stop while NATS is unavailable");
}

#[tokio::test]
#[ignore = "requires: WAMN_NATIVE_C_NATS_BIN"]
async fn a_platform_role_cannot_call_an_ungranted_operation() {
    let mut broker = Broker::new().await;
    let dir = tempfile::tempdir().unwrap();
    let connections = format!("{DIRECT}{}", broker.config.replace("admin", "visitor"));
    let edge = wamn_edge::serve(edge_config(dir.path(), &connections, DEVICES))
        .await
        .unwrap();
    broker.ready(1).await;
    let denied = request(&broker.client, "label/print", json!([]), 403).await;
    assert_eq!(denied["error"]["code"], "permission-denied");
    let absent = request(&broker.client, "missing", json!([]), 404).await;
    assert_eq!(absent["error"]["code"], "route-not-found");
    edge.stop().await.unwrap();
}

#[tokio::test]
#[ignore = "requires: WAMN_NATIVE_C_NATS_BIN"]
async fn weight_read_discards_old_input_limits_lines_and_recovers_after_timeout() {
    use std::io::{Read as _, Write as _};
    let mut broker = Broker::new().await;
    let directory = tempfile::tempdir().unwrap();
    let (controller, path) = pty::pseudo_terminal();
    let devices = DEVICES.replace("/missing-scale", path.to_str().unwrap());
    let edge = wamn_edge::serve(edge_config(
        directory.path(),
        &format!("{}{}", DIRECT, broker.config),
        &devices,
    ))
    .await
    .unwrap();
    broker.ready(1).await;
    let client = broker.client.clone();
    let _device = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOCTTY,
        rustix::fs::Mode::empty(),
    )
    .unwrap();
    rustix::fs::fcntl_setfl(&controller, rustix::fs::OFlags::NONBLOCK).unwrap();
    #[expect(deprecated, reason = "File keeps its descriptor open and unchanged")]
    let controller = tokio::io::unix::AsyncFd::new(controller).unwrap();
    let read = async |id: &str, reply: &[u8]| {
        let respond = async {
            let mut data = [0; 2];
            let mut remaining = &mut data[..];
            while !remaining.is_empty() {
                let n = controller
                    .async_io(tokio::io::Interest::READABLE, |mut port| {
                        port.read(remaining)
                    })
                    .await
                    .unwrap();
                assert_ne!(n, 0);
                remaining = &mut remaining[n..];
            }
            assert!(&data == b"W\n");
            controller.get_ref().write_all(reply).unwrap();
        };
        let (answer, result) = tokio::join!(
            invoke(&client, "weight/read", id, json!({"command":"W\n"})),
            tokio::time::timeout(Duration::from_secs(10), respond)
        );
        result.unwrap();
        answer
    };
    let first = read("first", b"1\r\n").await;
    assert!(first[0]["value"]["line"] == "1");
    controller.get_ref().write_all(b"old\n").unwrap();
    let fresh = read("fresh", b"2\n").await;
    assert!(fresh[0]["value"]["line"] == "2");
    let long = read("long", b"123456789\n").await;
    assert_eq!(long[0]["error"]["code"], "outcome-unknown");
    let silent = read("silent", b"").await;
    assert_eq!(silent[0]["error"]["code"], "outcome-unknown");
    let recovered = read("again", b"3\n").await;
    assert!(recovered[0]["value"]["line"] == "3");
    drop(client);
    edge.stop().await.unwrap();
}

// Keep Tokio from advancing time during socket I/O, with an independent real-time limit.
async fn with_paused_time<T>(work: impl Future<Output = T>) -> T {
    let (resume, paused) = std::sync::mpsc::channel();
    let mut hold =
        tokio::task::spawn_blocking(move || paused.recv_timeout(Duration::from_secs(90)));
    tokio::time::pause();
    let result = tokio::select! {
        result = work => result,
        _ = &mut hold => panic!("device exchange timed out"),
    };
    tokio::time::resume();
    resume.send(()).unwrap();
    hold.await.unwrap().unwrap();
    result
}

#[tokio::test]
#[ignore = "requires: WAMN_NATIVE_C_NATS_BIN"]
async fn platform_calls_wait_expire_and_refuse_overflow_and_shutdown() {
    use futures_util::StreamExt as _;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use wamn_routes::edge_call::STATUS;

    let mut broker = Broker::new().await;
    let directory = tempfile::tempdir().unwrap();
    let scale = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let devices = format!(
        "{}[connection.scale-command]\ntype = \"tcp\"\naddress = \"{}\"\n",
        DEVICES.split_once("[connection.scale-command]").unwrap().0,
        scale.local_addr().unwrap()
    );
    let edge = wamn_edge::serve(edge_config(
        directory.path(),
        &format!("{DIRECT}{}", broker.config),
        &devices,
    ))
    .await
    .unwrap();
    broker.ready(1).await;
    let client = &broker.client;
    let submit = async |id: &str, ms| {
        let inbox = client.new_inbox();
        let replies = client.subscribe(inbox.clone()).await.unwrap();
        let body = json!([{"request_id":id,"value":{"command":id}}]);
        client
            .publish_with_reply_and_headers(
                login::SUBJECT,
                inbox,
                nats::headers("weight/read", ms),
                body.to_string().into(),
            )
            .await
            .unwrap();
        replies
    };
    let busy = async |mut replies: async_nats::Subscriber| {
        let reply = replies.next().await.unwrap();
        assert!(reply.headers.unwrap().get(STATUS).unwrap().as_str() == "503");
        let body: Value = serde_json::from_slice(&reply.payload).unwrap();
        assert!(body["error"]["code"] == "device-busy");
    };
    let accept = async |id: u8| {
        let (mut stream, _) = scale.accept().await.unwrap();
        assert!(stream.read_u8().await.unwrap() == id);
        stream
    };
    with_paused_time(async {
        let mut active = Vec::new();
        for id in b'A'..=b'D' {
            let reply = submit(&char::from(id).to_string(), 30_000).await;
            active.push((accept(id).await, reply));
        }
        let expired = submit("E", 2_000).await;
        let mut fifth = submit("F", 30_000).await;
        let waiting = submit("G", 30_000).await;
        let last = submit("H", 30_000).await;
        busy(submit("I", 30_000).await).await;
        tokio::time::advance(Duration::from_secs(3)).await;
        let (mut first, mut reply) = active.pop().unwrap();
        first.write_all(b"1\n").await.unwrap();
        reply.next().await.unwrap();
        let mut next = accept(b'F').await;
        let stop = tokio::spawn(edge.stop());
        busy(waiting).await;
        busy(last).await;
        next.write_all(b"1\n").await.unwrap();
        fifth.next().await.unwrap();
        for (mut stream, mut reply) in active {
            stream.write_all(b"1\n").await.unwrap();
            reply.next().await.unwrap();
        }
        stop.await.unwrap().unwrap();
        drop(expired);
    })
    .await;
    assert_eq!(
        scale.into_std().unwrap().accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
