//! Anonymous writes replay the first answer without calling the guest again.

#[path = "support/platform.rs"]
mod platform;
#[path = "support/pty.rs"]
mod pty;
use std::fmt::Debug;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Request, StatusCode};
use hyper_util::{client::legacy::Client, rt::TokioExecutor};
use serde_json::{Value, json};
use tracing::field::{Field, Visit};
use tracing_subscriber::{Layer, layer::SubscriberExt as _};
use wamn_digest::{Digest, bytes_sha256, canonical_json_bytes};
use wamn_edge_document::edge_bundle::{BUNDLE_FILE_NAME, EdgeBundle, EdgeGrants, GRANTS_FILE_NAME};
use wamn_edge_document::{RELEASE_MANIFEST_FILE_NAME, ServingManifest};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/edge-device");
const ROUTE_HOST: &str = "edge.localhost";

fn copy_unregistered_bundle(directory: &Path, read_only_printer: bool) -> Digest {
    for entry in std::fs::read_dir(FIXTURE).expect("read the fixture directory") {
        let entry = entry.expect("read a fixture entry");
        std::fs::copy(entry.path(), directory.join(entry.file_name()))
            .expect("copy a fixture file");
    }

    let manifest_path = directory.join(RELEASE_MANIFEST_FILE_NAME);
    let bytes = std::fs::read(&manifest_path).expect("read the copied manifest");
    let mut manifest: ServingManifest = serde_json::from_slice(&bytes).expect("parse the manifest");
    for attachment in manifest.attachments.values_mut() {
        attachment.registered_operation = None;
    }
    manifest.components = std::mem::take(&mut manifest.components)
        .into_iter()
        .map(|mut component| {
            if read_only_printer {
                for connection in &mut component.descriptor.connections {
                    if connection
                        .store_alias
                        .name()
                        .is_some_and(|name| name.as_str() == "printer")
                    {
                        connection.mode = wamn_package::ConnectionMode::Read;
                    }
                }
            }
            for operation in component.descriptor.operations.values_mut() {
                operation.registered_operation = None;
                operation.committed_result_schema = None;
            }
            component
        })
        .collect();
    let manifest = manifest.canonical_bytes();
    std::fs::write(manifest_path, &manifest).expect("write the unregistered manifest");

    let grants = canonical_json_bytes(&json!(EdgeGrants::default()));
    std::fs::write(directory.join(GRANTS_FILE_NAME), &grants).expect("write the empty grants");

    let bundle_path = directory.join(BUNDLE_FILE_NAME);
    let bytes = std::fs::read(&bundle_path).expect("read the copied bundle");
    let mut bundle: EdgeBundle = serde_json::from_slice(&bytes).expect("parse the bundle");
    bundle.manifest = bytes_sha256(&manifest);
    bundle.grants = bytes_sha256(&grants);
    let bundle = canonical_json_bytes(&json!(bundle));
    std::fs::write(bundle_path, &bundle).expect("write the unregistered bundle");
    bytes_sha256(&bundle)
}

#[derive(Default)]
struct Observed {
    addr: OnceLock<SocketAddr>,
    calls: AtomicUsize,
}

fn observe_edge() -> (Arc<Observed>, tracing::subscriber::DefaultGuard) {
    let observed = Arc::new(Observed::default());
    let subscriber = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(ObserveEdge(Arc::clone(&observed))),
    );
    (observed, subscriber)
}

struct ObserveEdge(Arc<Observed>);

impl<S: tracing::Subscriber> Layer<S> for ObserveEdge {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "wamn_edge::serve" {
            event.record(&mut ListenAddress(&self.0.addr));
        }
    }

    fn on_new_span(
        &self,
        span: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if span.metadata().name() == "wamn.operation.call" {
            self.0.calls.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct ListenAddress<'a>(&'a OnceLock<SocketAddr>);

impl Visit for ListenAddress<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "addr" {
            let addr = format!("{value:?}")
                .parse()
                .expect("parse the edge listen address");
            self.0
                .set(addr)
                .expect("the edge reports one listen address");
        }
    }
}

const DEVICES: &str = include_str!("support/devices.toml");

fn edge_config(directory: &Path, connections: &str, devices: &str) -> wamn_edge::EdgeConfig {
    configure(
        directory,
        connections,
        devices,
        copy_unregistered_bundle(directory, false),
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

[http]
route_host = "{ROUTE_HOST}"
listen = "127.0.0.1:0"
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

async fn invoke(
    client: &Client<hyper_util::client::legacy::connect::HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    path: &str,
    id: &str,
    value: Value,
) -> Value {
    let request = Request::post(format!("http://{addr}/{path}-anonymous"))
        .header("host", ROUTE_HOST)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(
            json!([{"request_id":id,"value":value}]).to_string(),
        )))
        .unwrap();
    let response = client.request(request).await.unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice::<Value>(&bytes).unwrap()
}

async fn ask(
    client: &Client<hyper_util::client::legacy::connect::HttpConnector, Full<Bytes>>,
    addr: SocketAddr,
    id: &str,
) -> Value {
    invoke(client, addr, "counter/ask", id, json!({"id":"one"})).await
}

#[tokio::test]
async fn counter_ask_sends_no_authorization_to_local_http() {
    let (observed, _subscriber) = observe_edge();
    let directory = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let connections = format!(
        r#"
[connection.platform]
type = "http"
url = "http://{}/local"
[connection.readings]
type = "http"
url = "https://example.test"
"#,
        listener.local_addr().unwrap()
    );
    let edge = wamn_edge::serve(edge_config(directory.path(), &connections, DEVICES))
        .await
        .unwrap();
    let addr = *observed.addr.get().unwrap();
    let client = Client::builder(TokioExecutor::new()).build_http();
    let server = async {
        let (tcp, _) = listener.accept().await.unwrap();
        let service =
            hyper::service::service_fn(async |request: Request<hyper::body::Incoming>| {
                assert_eq!(request.uri(), "/local/counter/get?id=%22one%22");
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
        tokio::join!(ask(&client, addr, "local"), server)
    })
    .await
    .unwrap();
    assert_eq!(answer[0]["value"]["label"], "local", "{answer}");
    drop(client);
    edge.stop().await.unwrap();
}

#[tokio::test]
async fn anonymous_writes_replay_once_and_questions_call_the_platform_directly() {
    let observed = Arc::new(Observed::default());
    tracing::subscriber::set_global_default(
        tracing_subscriber::registry().with(ObserveEdge(Arc::clone(&observed))),
    )
    .expect("install the subscriber for this test process");

    let directory = tempfile::tempdir().expect("create the edge run directory");
    let (mut server, _token) = platform::Platform::new(directory.path()).await;
    let task = server.start();
    let edge = wamn_edge::serve(edge_config(directory.path(), &server.config, DEVICES))
        .await
        .expect("start the edge");
    let addr = observed.addr.get().expect("the edge reported its address");
    let client = Client::builder(TokioExecutor::new()).build_http();
    let key = "reading-1";
    let captured_at = "2026-11-30T00:00:00.000000Z";
    let payload = Bytes::from(
        json!([{"request_id": key, "value": {"frame": "12.5 kg", "captured_at": captured_at}}])
            .to_string(),
    );
    let post = async || {
        let request = Request::post(format!("http://{addr}/reading/send-anonymous"))
            .header("host", ROUTE_HOST)
            .header("content-type", "application/json")
            .header("connection", "close")
            .body(Full::new(payload.clone()))
            .expect("build the reading request");
        let response = client.request(request).await.expect("post the reading");
        let (parts, body) = response.into_parts();
        let body = body.collect().await.expect("read the answer").to_bytes();
        assert_eq!(parts.status, StatusCode::OK, "{}", body.escape_ascii());
        serde_json::from_slice::<Value>(&body).expect("parse the reading answer")
    };
    let (first, replay) = tokio::time::timeout(Duration::from_secs(30), async {
        (post().await, post().await)
    })
    .await
    .expect("the edge answers both requests");

    let answer = &first[0];
    assert_eq!(answer["request_id"], key);
    assert!(
        answer.get("value").is_some() && answer.get("error").is_none(),
        "{answer}"
    );
    assert_eq!(replay, first);
    assert_eq!(
        observed.calls.load(Ordering::Relaxed),
        1,
        "the guest runs once for the repeated key"
    );
    assert_eq!(answer["value"]["status"], 202);
    let call = server.next().await;
    assert_eq!(call.body[0]["request_id"], key);
    call.accept();
    let (answer, ()) = tokio::join!(ask(&client, *addr, "question"), async {
        let call = server.next().await;
        assert!(call.authorized);
        assert_eq!(call.path, "/plant/app/api/counter/get?id=%22one%22");
        call.answer(200, json!([{"value":{"label":"result"}}]));
    });
    assert_eq!(answer[0]["value"]["label"], "result", "{answer}");
    task.abort();
    let _ = task.await;
    let error = ask(&client, *addr, "offline").await;
    assert!(error[0].get("error").is_some(), "{error}");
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
    let digest = copy_unregistered_bundle(directory.path(), true);
    let config = configure(directory.path(), DIRECT, DEVICES, digest);
    let error = wamn_edge::serve(config).await.unwrap_err();
    assert!(error.to_string().contains("printer"), "{error:#}");
}

#[tokio::test]
async fn label_print_never_saves_or_repeats_a_failed_write() {
    use tokio::io::AsyncReadExt as _;
    use tokio::net::TcpListener;

    let (observed, _subscriber) = observe_edge();
    let directory = tempfile::tempdir().unwrap();
    let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let printer = reserved.local_addr().unwrap();
    let devices = DEVICES.replace("127.0.0.1:9100", &printer.to_string());
    let edge = wamn_edge::serve(edge_config(directory.path(), DIRECT, &devices))
        .await
        .unwrap();
    let addr = *observed.addr.get().unwrap();
    let client = Client::builder(TokioExecutor::new()).build_http();
    drop(reserved);
    let failed = invoke(
        &client,
        addr,
        "label/print",
        "offline",
        json!({"text":"discard"}),
    )
    .await;
    assert!(failed[0].get("error").is_some(), "{failed}");
    // The edge holds SQLite exclusively until it stops.
    drop(client);
    edge.stop().await.unwrap();
    assert_no_pending_requests(directory.path()).await;
    let listener = TcpListener::bind(printer).await.unwrap();
    let label = " 12.5 kg\r\n";
    let (observed, _subscriber) = observe_edge();
    let config = wamn_edge::EdgeConfig::load(&directory.path().join("edge.toml")).unwrap();
    let edge = wamn_edge::serve(config).await.unwrap();
    let addr = *observed.addr.get().unwrap();
    let client = Client::builder(TokioExecutor::new()).build_http();
    let answer = invoke(
        &client,
        addr,
        "label/print",
        "online",
        json!({"text":label}),
    )
    .await;
    assert_eq!(answer[0]["value"]["sent"], true, "{answer}");
    let received = tokio::time::timeout(Duration::from_secs(5), async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut received = Vec::new();
        stream.read_to_end(&mut received).await.unwrap();
        received
    })
    .await
    .unwrap();
    assert_eq!(received, label.as_bytes());
    assert_eq!(
        listener.into_std().unwrap().accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(client);
    edge.stop().await.unwrap();
}

#[tokio::test]
async fn weight_read_discards_old_input_limits_lines_and_recovers_after_timeout() {
    use std::io::{Read as _, Write as _};
    let (observed, _subscriber) = observe_edge();
    let directory = tempfile::tempdir().unwrap();
    let (controller, path) = pty::pseudo_terminal();
    let devices = DEVICES.replace("/missing-scale", path.to_str().unwrap());
    let edge = wamn_edge::serve(edge_config(directory.path(), DIRECT, &devices))
        .await
        .unwrap();
    let addr = *observed.addr.get().unwrap();
    let client = Client::builder(TokioExecutor::new()).build_http();
    let _device = std::fs::File::open(path).unwrap();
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
            assert_eq!(&data, b"W\n");
            controller.get_ref().write_all(reply).unwrap();
        };
        let (answer, result) = tokio::join!(
            invoke(&client, addr, "weight/read", id, json!({"command":"W\n"})),
            tokio::time::timeout(Duration::from_secs(10), respond)
        );
        result.unwrap();
        answer
    };
    let first = read("first", b"1\r\n").await;
    assert_eq!(first[0]["value"]["line"], "1", "{first}");
    controller.get_ref().write_all(b"old\n").unwrap();
    let fresh = read("fresh", b"2\n").await;
    assert_eq!(fresh[0]["value"]["line"], "2", "{fresh}");
    let long = read("long", b"123456789\n").await;
    assert_eq!(long[0]["error"]["code"], "too_large", "{long}");
    let silent = read("silent", b"").await;
    assert_eq!(silent[0]["error"]["code"], "timeout", "{silent}");
    let recovered = read("again", b"3\n").await;
    assert_eq!(recovered[0]["value"]["line"], "3", "{recovered}");
    drop(client);
    edge.stop().await.unwrap();
}
