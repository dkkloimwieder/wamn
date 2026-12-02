//! The forwarder resumes after a process kill before or during a send.
//! The forwarder stops after `credential_bound` consecutive credential failures.
//!
//! The test runs `wamn-edge` with a configuration file and a pseudo-terminal
//! as its device. An HTTPS server in the test checks the device PAT and applies
//! each key once. `support::copy_bundle` copies the committed bundle fixture.

mod support;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_rustls::TlsAcceptor;
use wamn_edge::run_refusals;

use support::{
    ATTACHMENT, ENV, Edge, HOST, ORG, PRINCIPAL, PROJECT, ROLE, STEP, bundle, copy_bundle,
    pseudo_terminal,
};

const TOKEN: &str = "wamn_pat_edge_forward_test";
/// A PAT that the platform does not accept.
const EXPIRED_TOKEN: &str = "wamn_pat_edge_forward_expired";
const REFUSED_FRAME: &str = "refuse me";

/// What the platform received and applied.
#[derive(Default)]
struct Received {
    /// The requests, with or without a valid PAT.
    requests: usize,
    /// Every request element, in order of arrival.
    request_elements: Vec<Value>,
    /// The answer of each applied key.
    applied: BTreeMap<String, Value>,
    /// Hold the answer of the next new key, and never send it.
    hold_next: bool,
}

/// An HTTPS platform route that applies each idempotency key once.
struct Platform {
    received: Arc<Mutex<Received>>,
    /// Fired when the platform holds an answer.
    held: Arc<Notify>,
}

impl Platform {
    fn new() -> Self {
        Self {
            received: Arc::default(),
            held: Arc::default(),
        }
    }

    /// Serve on `listener` with `acceptor` until the test ends.
    fn serve(&self, listener: TcpListener, acceptor: TlsAcceptor) {
        let (received, held) = (Arc::clone(&self.received), Arc::clone(&self.held));
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.expect("accept");
                let (acceptor, received, held) =
                    (acceptor.clone(), Arc::clone(&received), Arc::clone(&held));
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let (status, answer) = match read_request(&mut stream).await {
                        Some((path, authorization, body)) if path == "/samples" => {
                            let Some(answer) = handle(&received, &authorization, &body) else {
                                held.notify_one();
                                return std::future::pending().await;
                            };
                            answer
                        }
                        Some(_) => (404, "[]".to_owned()),
                        None => (400, "[]".to_owned()),
                    };
                    let response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: \
                         {}\r\nConnection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
    }

    fn received(&self) -> std::sync::MutexGuard<'_, Received> {
        self.received.lock().expect("platform state")
    }
}

/// Read one request and return its path, authorization header and body.
async fn read_request(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Option<(String, String, Vec<u8>)> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    let head_end = loop {
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let head = String::from_utf8(bytes[..head_end].to_vec()).ok()?;
    let path = head.lines().next()?.split_whitespace().nth(1)?;
    let header = |name: &str| {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
    };
    let length: usize = header("content-length")?.parse().ok()?;
    while bytes.len() < head_end + length {
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    Some((
        path.to_owned(),
        header("authorization").unwrap_or_default(),
        bytes[head_end..head_end + length].to_vec(),
    ))
}

/// The status and body that answer one request, or `None` to hold it.
fn handle(received: &Mutex<Received>, authorization: &str, body: &[u8]) -> Option<(u16, String)> {
    let mut received = received.lock().expect("platform state");
    received.requests += 1;
    if authorization != format!("Bearer {TOKEN}") {
        return Some((401, "[]".to_owned()));
    }
    let request_elements: Vec<Value> =
        serde_json::from_slice(body).expect("a request element list");
    let request_element = request_elements
        .into_iter()
        .next()
        .expect("one request element");
    let request_id = request_element["request_id"].clone();
    let key = request_element["value"]["idempotency_key"]
        .as_str()
        .expect("the forward writes the key field")
        .to_owned();
    received.request_elements.push(request_element.clone());
    if let Some(answer) = received.applied.get(&key) {
        let answer = json!([{"request_id": request_id, "value": answer}]);
        return Some((200, answer.to_string()));
    }
    if request_element["value"]["frame"] == REFUSED_FRAME {
        let answer = json!([{
            "request_id": request_id,
            "error": {"code": "invalid_input", "message": "the frame is not a weight"},
        }]);
        return Some((200, answer.to_string()));
    }
    let answer = json!({"applied": key});
    received.applied.insert(key, answer.clone());
    if std::mem::take(&mut received.hold_next) {
        return None;
    }
    Some((
        200,
        json!([{"request_id": request_id, "value": answer}]).to_string(),
    ))
}

/// A certificate authority, and a TLS acceptor for 127.0.0.1 that it signs.
fn tls(directory: &Path) -> (PathBuf, TlsAcceptor) {
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("CA parameters");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca_key = KeyPair::generate().expect("CA key");
    let ca = ca_params.self_signed(&ca_key).expect("CA certificate");
    let issuer = Issuer::new(ca_params, ca_key);
    let server_key = KeyPair::generate().expect("server key");
    let server = CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .expect("server parameters")
        .signed_by(&server_key, &issuer)
        .expect("server certificate");
    let ca_file = directory.join("platform-ca.pem");
    std::fs::write(&ca_file, ca.pem()).expect("write the CA file");
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("TLS versions")
    .with_no_client_auth()
    .with_single_cert(
        vec![server.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(server_key.serialize_der()).into(),
    )
    .expect("server TLS");
    (ca_file, TlsAcceptor::from(Arc::new(config)))
}

/// A free local port. The platform binds it later, so the forward first finds
/// no platform.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind a port")
        .local_addr()
        .expect("port")
        .port()
}

/// Write the child configuration and return its path and temporary token file.
fn configuration(
    directory: &Path,
    digest: &wamn_digest::Digest,
    device: &Path,
    url: &str,
    ca_file: &Path,
    token: &str,
    credential_bound: u32,
) -> (PathBuf, NamedTempFile) {
    let mut token_file = NamedTempFile::new().expect("create the temporary token file");
    token_file
        .write_all(token.as_bytes())
        .expect("write the token file");
    let text = format!(
        r#"
[target]
org = "{ORG}"
project = "{PROJECT}"
env = "{ENV}"

[release]
dir = "{dir}"
digest = "{digest}"

[store]
db = "{db}"

[http]
route_host = "{HOST}"
listen = "127.0.0.1:0"

[device]
attachment = "{ATTACHMENT}"
principal = "{PRINCIPAL}"
role = "{ROLE}"

[device.serial]
path = "{device}"
baud = 9600
max_frame = 64

[forward]
url = "{url}"
token_file = "{token}"
ca_file = "{ca}"
key_field = "value.idempotency_key"
credential_bound = {credential_bound}
"#,
        dir = directory.display(),
        db = directory.join("edge.db").display(),
        device = device.display(),
        token = token_file.path().display(),
        ca = ca_file.display(),
    );
    let path = directory.join("edge.toml");
    std::fs::write(&path, text).expect("write the configuration");
    (path, token_file)
}

/// Wait until `done` holds for the platform.
async fn until(platform: &Platform, what: &str, done: impl Fn(&Received) -> bool) {
    let deadline = Instant::now() + STEP;
    while !done(&platform.received()) {
        assert!(Instant::now() < deadline, "the platform never saw {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Two frames are stored while the platform is down, and the edge is killed.
/// The first forward after the restart reaches the platform, which applies it
/// and never answers, and the edge is killed again. After the second restart
/// the edge sends that sample again with the same key and body, the platform
/// applies each key once, and the export ran once per frame. A frame that the
/// platform refuses is stored as refused and sent once.
#[tokio::test(flavor = "multi_thread")]
async fn a_sample_is_forwarded_once_across_kills() {
    let (directory, digest) = bundle("forward");
    let (mut controller, device) = pseudo_terminal();
    let port = free_port();
    let (ca_file, acceptor) = tls(&directory);
    let url = format!("https://127.0.0.1:{port}/samples");
    let (config, _token_file) =
        configuration(&directory, &digest, &device, &url, &ca_file, TOKEN, 5);
    let db = directory.join("edge.db");

    // The platform is down: the samples are stored and the forward fails.
    let mut edge = Edge::start(&config).await;
    controller
        .write_all(b"12.5 kg\n13.0 kg\n")
        .expect("send the frames");
    let down = edge
        .wait_for(|state| state["samples"]["pending"] == 2)
        .await;
    {
        let observed = &(down["forward"]);
        assert_eq!(observed["credential_failures"], serde_json::json!(0));
        assert_eq!(observed["stopped"], serde_json::json!(false));
    };
    {
        let observed = &(down["samples"]);
        assert_eq!(observed["pending"], serde_json::json!(2));
        assert!(observed["refused"].as_array().expect("array").is_empty());
    };
    edge.kill();

    // The platform applies the first sample and holds its answer.
    let platform = Platform::new();
    platform.received().hold_next = true;
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("bind the platform port");
    platform.serve(listener, acceptor);
    let held = Arc::clone(&platform.held);
    let edge = Edge::start(&config).await;
    tokio::time::timeout(STEP, held.notified())
        .await
        .expect("the platform receives the first sample");
    edge.kill();

    // The restarted edge sends the held sample again, then the second.
    let mut edge = Edge::start(&config).await;
    until(&platform, "both samples", |received| {
        received.request_elements.len() >= 3
    })
    .await;
    controller
        .write_all(format!("{REFUSED_FRAME}\n").as_bytes())
        .expect("send the refused frame");
    let refused = edge
        .wait_for(|state| {
            state["samples"]["pending"] == 0
                && state["samples"]["refused"]
                    .as_array()
                    .is_some_and(|samples| samples.len() == 1)
        })
        .await;
    edge.kill();

    let refused_key = {
        let received = platform.received();
        let keys: Vec<&str> = received
            .request_elements
            .iter()
            .map(|request_element| {
                let key = request_element["request_id"]
                    .as_str()
                    .expect("a request id");
                assert_eq!(
                    request_element["value"]["idempotency_key"], key,
                    "one key for both"
                );
                key
            })
            .collect();
        assert_eq!(keys.len(), 4, "{keys:?}");
        assert_eq!(keys[0], keys[1], "the held sample is sent again");
        assert_eq!(
            received.request_elements[0], received.request_elements[1],
            "with the same body"
        );
        assert_eq!(received.applied.len(), 2, "each sample is applied once");
        assert_eq!(
            received.request_elements[3]["value"]["frame"], REFUSED_FRAME,
            "the refused sample is sent once"
        );
        keys[3].to_owned()
    };
    let entries = refused["samples"]["refused"]
        .as_array()
        .expect("the refused samples");
    assert_eq!(refused["samples"]["pending"], 0, "{refused}");
    assert_eq!(entries.len(), 1, "{refused}");
    assert_eq!(entries[0]["sample_key"], refused_key);
    assert!(entries[0]["captured_at"].is_string(), "{refused}");
    assert!(entries[0]["reason"].is_string());

    assert_eq!(stored_keys(&directory).await, [refused_key.as_str()]);

    let command = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let listed = run_refusals(&command(&["list"]), &db).await.unwrap();
    let mut lines = listed.lines();
    assert_eq!(
        lines.next().and_then(|line| line.split('\t').next()),
        Some(refused_key.as_str())
    );
    assert!(lines.next().is_none());
    run_refusals(&command(&["resolve", &refused_key]), &db)
        .await
        .expect("resolve the refused sample");
    assert!(
        run_refusals(&command(&["list"]), &db)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(stored_keys(&directory).await.is_empty());
}

/// With `credential_bound` 1, the first 401 stops the forward. The device loop
/// still stores each frame, the platform saw one request, and the samples stay
/// pending, never refused. The unit test of `stops_at_bound` in
/// `src/forward.rs` holds the count of failures in a row.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_pat_stops_the_forward_at_the_bound() {
    let (directory, digest) = bundle("forward-credential");
    let (mut controller, device) = pseudo_terminal();
    let port = free_port();
    let (ca_file, acceptor) = tls(&directory);
    let url = format!("https://127.0.0.1:{port}/samples");
    let (config, _token_file) = configuration(
        &directory,
        &digest,
        &device,
        &url,
        &ca_file,
        EXPIRED_TOKEN,
        1,
    );
    let platform = Platform::new();
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("bind the platform port");
    platform.serve(listener, acceptor);

    let mut edge = Edge::start(&config).await;
    controller.write_all(b"12.5 kg\n").expect("send a frame");
    edge.wait_for(|state| state["forward"]["stopped"] == true)
        .await;
    controller.write_all(b"13.0 kg\n").expect("send a frame");
    let stopped = edge
        .wait_for(|state| state["samples"]["pending"] == 2)
        .await;
    {
        let observed = &(stopped["forward"]);
        assert_eq!(observed["credential_failures"], serde_json::json!(1));
        assert_eq!(observed["stopped"], serde_json::json!(true));
    };
    {
        let observed = &(stopped["samples"]);
        assert_eq!(observed["pending"], serde_json::json!(2));
        assert!(observed["refused"].as_array().expect("array").is_empty());
    };
    edge.kill();
    assert_eq!(
        platform.received().requests,
        1,
        "one request, then the stop"
    );

    assert_eq!(samples_where(&directory, "refused_at IS NULL").await, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_route_stops_the_forward_and_leaves_the_sample_pending() {
    let directory = tempfile::Builder::new()
        .prefix("edge-forward-route-")
        .tempdir()
        .expect("create the edge run directory");
    let path = directory.path();
    let digest = copy_bundle(path);
    let (mut controller, device) = pseudo_terminal();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the platform port");
    let address = listener.local_addr().expect("read the platform address");
    let url = format!("https://{address}/missing");
    let (ca_file, acceptor) = tls(path);
    let (config, _token_file) = configuration(path, &digest, &device, &url, &ca_file, TOKEN, 5);
    Platform::new().serve(listener, acceptor);

    let mut edge = Edge::start(&config).await;
    controller.write_all(b"12.5 kg\n").expect("send a frame");
    edge.wait_for(|state| state["forward"]["stopped"] == true)
        .await;
    edge.kill();
    assert_eq!(samples_where(path, "refused_at IS NULL").await, 1);
}

async fn sample_database(directory: &Path) -> sqlx::SqlitePool {
    sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(directory.join("edge.db"))
            .read_only(true),
    )
    .await
    .unwrap()
}

async fn stored_keys(directory: &Path) -> Vec<String> {
    let pool = sample_database(directory).await;
    let keys =
        sqlx::query_scalar("SELECT sample_key FROM sample UNION SELECT idempotency_key FROM claim")
            .fetch_all(&pool)
            .await
            .unwrap();
    pool.close().await;
    keys
}

async fn samples_where(directory: &Path, condition: &str) -> i64 {
    let pool = sample_database(directory).await;
    let count = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM sample WHERE {condition}"
    )))
    .fetch_one(&pool)
    .await
    .unwrap();
    pool.close().await;
    count
}
