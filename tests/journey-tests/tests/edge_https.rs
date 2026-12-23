//! A serial reading and a direct question reach the deployed fixture over HTTPS.
mod common;

use anyhow::{Context as _, Result, ensure};
use common::{
    Org,
    cluster_support::NATS,
    host::{self, FIXTURE},
};
use http_body_util::{BodyExt as _, Empty, Full};
use hyper::{Request, body::Bytes};
use hyper_util::{
    client::legacy::Client,
    rt::{TokioExecutor, TokioIo},
};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use serde_json::{Value, json};
use std::{
    fs::{self, File, Permissions},
    io::{ErrorKind, Write as _},
    net::{SocketAddr, TcpListener},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpStream, UnixStream},
    process::Command,
    task::JoinSet,
    time::{sleep, timeout},
};
use uuid::Uuid;
use wamn_digest::{Digest, bytes_sha256, canonical_json_bytes};
use wamn_edge_document::{
    RELEASE_MANIFEST_FILE_NAME, ServingManifest,
    edge_bundle::{BUNDLE_FILE_NAME, EdgeBundle, EdgeGrants, GRANTS_FILE_NAME},
};

const HOST: &str = "edge.localhost";

common::journey! {
    async fn edge_https() -> anyhow::Result<()> {
        let source = host::fixture();
        let env = Org::create().await?.apply_without_grant_cache(FIXTURE).await?;
        env.deploy(&source, FIXTURE).await?;
        let org = &env.org;
        let api = env.app_api_url(FIXTURE)?;
        common::prepare_caller_role(org, &source, &api).await?;
        let mut observer = env.observe().await?;
        let db = &mut observer.connection;
        let private = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let dir = private.path();
        let device_command = |command: &mut std::process::Command, action: &str| {
            command.args(["edge-device", action, "--project", env.triple.project.as_str()])
                .arg("--env").arg(&env.file).args(["--name", "scale"]);
        };
        let mut create = org.command().await?;
        device_command(&mut create, "create");
        create.args(["--display-name", "Scale", "--role", common::CALLER_ROLE])
            .args(["--lifetime-seconds", "900", "--output-dir"]).arg(dir);
        common::run(create).await?;
        let pat = dir.join("scale.pat");
        let outputs = &org.cluster.outputs;
        let mut gateway = outputs.web_address;
        gateway.set_port(443);
        let nats_host = format!("{NATS}.{}", outputs.base_domain);
        // The WebSocket client dials only the first address of the name.
        let mut relay_address = tokio::net::lookup_host((nats_host.as_str(), 0)).await?
            .next().context("the NATS host name has no address")?;
        ensure!(relay_address.ip().is_loopback(), "{nats_host} is not a loopback name");
        relay_address.set_port(0);
        let listener = Arc::new(tokio::net::TcpListener::bind(relay_address).await?);
        let nats_url = format!("wss://{nats_host}:{}", listener.local_addr()?.port());
        let mut relay = JoinSet::new();
        relay.spawn(forward(Arc::clone(&listener), gateway));
        let ca = common::secret_key(&org.cluster.client, "hosts", "wamn-edge-ca", "tls.crt").await?;
        fs::write(dir.join("ca.pem"), &ca)?;
        let digest = copy_bundle(dir)?;
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
        grantpt(&controller)?;
        unlockpt(&controller)?;
        let device = ptsname(&controller, Vec::new())?.into_string()?;
        let mut serial = File::from(controller);
        let addr = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let config = dir.join("edge.toml");
        let url = api.replacen("http://", "https://", 1);
        fs::write(
            &config,
            format!(
                r#"
[target]
org = "org-a"
project = "plant"
env = "edge"
[release]
dir = "{root}"
digest = "{digest}"
[store]
db = "{root}/edge.db"
[http]
route_host = "{HOST}"
listen = "{addr}"
[platform]
url = "{nats_url}"
creds_file = "{root}/scale.creds"
ca_file = "{root}/ca.pem"
max_reconnect_wait_seconds = 2
[device]
connection = "scale"
attachment = "reading-send-http"
principal = "{principal}"
role = "admin"
[connection.scale]
type = "serial"
path = "{device}"
baud = 9600
max_frame = 256
[connection.printer]
type = "tcp"
address = "127.0.0.1:9100"
[connection.scale-command]
type = "serial"
path = "{root}/unused-scale"
baud = 9600
max_frame = 256
[connection.readings]
type = "http"
url = "{url}"
token_file = "{root}/scale.pat"
ca_file = "{root}/ca.pem"
store_and_forward = true
retry_wait_seconds = 1
max_retry_wait_seconds = 2
max_reconnect_wait_seconds = 2
timeout_seconds = 5
[connection.platform]
type = "http"
url = "{url}"
token_file = "{root}/scale.pat"
ca_file = "{root}/ca.pem"
"#,
                root = dir.display(),
                principal = Uuid::new_v4()
            ),
        )?;
        let program = org.cluster.outputs.wamn.with_file_name("wamn-edge");
        let mut edge = Command::new(&program)
            .kill_on_drop(true)
            .arg("--config")
            .arg(&config)
            .spawn()?;
        let socket = dir.join("status.sock");
        let initial = wait(&mut edge, &socket, |s| s["platform"]["up"] == true).await?;
        let connected = initial["platform"]["last_success"].as_str().context("first connection")?;
        let mut status = std::process::Command::new(&program);
        status.arg("--config").arg(&config).arg("status");
        ensure!(common::run(status).await?.lines().any(|line| line == "platform.up\ttrue"),
            "edge status did not report a platform connection");

        relay.shutdown().await;
        wait(&mut edge, &socket, |s| s["platform"]["up"] == false).await?;
        let first = Uuid::new_v4().to_string();
        writeln!(serial, "{first}")?;
        let id = delivered(db, &first).await?;
        wait(&mut edge, &socket, |s| readings(s, true, 0)).await?;
        ensure!(question(addr, &id).await? == first, "counter label differs");
        relay.spawn(forward(listener, gateway));
        wait(&mut edge, &socket, |s| {
            let platform = &s["platform"];
            platform["up"] == true && platform["last_success"].as_str().is_some_and(|t| t > connected)
        }).await?;
        let token = fs::read_to_string(&pat)?;
        fs::write(&pat, "bad-token")?;
        let second = Uuid::new_v4().to_string();
        writeln!(serial, "{second}")?;
        wait(&mut edge, &socket, |s| readings(s, false, 1)).await?;
        ensure!(
            rows(db, &second).await?.is_empty(),
            "bad token created a counter"
        );
        fs::write(pat, &token)?;
        wait(&mut edge, &socket, |s| readings(s, true, 0)).await?;
        delivered(db, &second).await?;
        for label in [&first, &second] {
            ensure!(rows(db, label).await?.len() == 1, "expected one counter for {label}");
        }
        let mut revoke = org.command().await?;
        device_command(&mut revoke, "revoke");
        common::run(revoke).await?;
        let refused = Uuid::new_v4().to_string();
        writeln!(serial, "{refused}")?;
        wait(&mut edge, &socket, |s| {
            let platform = &s["platform"];
            readings(s, false, 1) && platform["up"] == false
                && platform["last_error"].as_str().is_some_and(|e| !e.is_empty())
        }).await?;
        let request = Request::get(format!("{url}/widget/list?selector=%7B%7D"))
            .header("authorization", format!("Bearer {token}")).body(Bytes::new())?;
        let response = common::https_client(&ca, gateway)?.send(request).await?;
        ensure!(response.status == hyper::StatusCode::UNAUTHORIZED, "revoked device returned {}", response.status);
        ensure!(rows(db, &refused).await?.is_empty(), "revoked device created a counter");
        let refusal = async_nats::ConnectOptions::new()
            .add_root_certificates(dir.join("ca.pem"))
            .credentials_file(dir.join("scale.creds")).await?
            .connect(&nats_url).await
            .err().context("NATS accepted the login of a revoked device")?;
        ensure!(refusal.kind() == async_nats::ConnectErrorKind::AuthorizationViolation,
            "NATS did not refuse the login: {}", refusal.kind());
        if let Some(result) = relay.try_join_next() {
            result??;
        }
        edge.kill().await?;
        Ok(())
    }
}

// Forward opaque TLS bytes so only this device loses its WebSocket.
async fn forward(listener: Arc<tokio::net::TcpListener>, gateway: SocketAddr) -> Result<()> {
    let mut copies = JoinSet::new();
    loop {
        let (mut edge, _) = listener.accept().await?;
        let mut server = TcpStream::connect(gateway).await?;
        while copies.try_join_next().is_some() {}
        copies.spawn(async move {
            // Either endpoint can reset the stream during reconnect or revocation.
            let _ = tokio::io::copy_bidirectional(&mut edge, &mut server).await;
        });
    }
}

fn readings(status: &Value, up: bool, waiting: usize) -> bool {
    let state = &status["connections"]["readings"];
    state["up"] == up && state["waiting"] == waiting
}

async fn wait(
    edge: &mut tokio::process::Child,
    socket: &Path,
    ready: impl Fn(&Value) -> bool,
) -> Result<Value> {
    timeout(Duration::from_secs(45), async {
        loop {
            ensure!(
                edge.try_wait()?.is_none(),
                "edge exited before reporting status"
            );
            match UnixStream::connect(socket).await {
                Ok(stream) => {
                    let status = read_status(stream).await?;
                    if ready(&status) {
                        return Ok(status);
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::NotFound | ErrorKind::ConnectionRefused
                    ) => {}
                Err(error) => return Err(error.into()),
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("waiting for edge status")?
}

async fn read_status(stream: UnixStream) -> Result<Value> {
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let request = Request::get("/status")
        .header("host", "localhost")
        .body(Empty::<Bytes>::new())?;
    let response = sender.send_request(request).await?;
    ensure!(
        response.status().is_success(),
        "edge status returned {}",
        response.status()
    );
    Ok(serde_json::from_slice(
        &response.into_body().collect().await?.to_bytes(),
    )?)
}

async fn rows(db: &mut sqlx::PgConnection, label: &str) -> Result<Vec<String>> {
    Ok(
        sqlx::query_scalar("SELECT id::text FROM inventory.counter WHERE label = $1")
            .bind(label)
            .fetch_all(db)
            .await?,
    )
}

async fn delivered(db: &mut sqlx::PgConnection, label: &str) -> Result<String> {
    timeout(Duration::from_secs(45), async {
        loop {
            let mut ids = rows(db, label).await?;
            if let Some(id) = ids.pop() {
                ensure!(ids.is_empty(), "duplicate reading {label}");
                return Ok(id);
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("waiting for a counter")?
}

async fn question(addr: SocketAddr, id: &str) -> Result<String> {
    let client = Client::builder(TokioExecutor::new()).build_http();
    let body = json!([{"request_id":Uuid::new_v4().to_string(),"value":{"id":id}}]);
    let request = Request::post(format!("http://{addr}/counter/ask-anonymous"))
        .header("host", HOST)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body.to_string())))?;
    let response = client.request(request).await?;
    ensure!(
        response.status().is_success(),
        "question returned {}",
        response.status()
    );
    let answer: Value = serde_json::from_slice(&response.into_body().collect().await?.to_bytes())?;
    Ok(answer[0]["value"]["label"]
        .as_str()
        .context("missing counter label")?
        .into())
}

// Permit anonymous questions in the private copy. Keep the device grant for readings.
fn copy_bundle(dir: &Path) -> Result<Digest> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../services/edge/tests/fixtures/edge-device");
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        fs::copy(entry.path(), dir.join(entry.file_name()))?;
    }
    let path = dir.join(RELEASE_MANIFEST_FILE_NAME);
    let mut manifest: ServingManifest = serde_json::from_slice(&fs::read(&path)?)?;
    let question = manifest
        .attachment(&"counter-ask-anonymous".parse()?)
        .context("question attachment")?
        .operation
        .clone();
    for attachment in manifest
        .attachments
        .values_mut()
        .filter(|a| a.operation == question)
    {
        attachment.registered_operation = None;
    }
    manifest.components = manifest
        .components
        .into_iter()
        .map(|mut component| {
            if let Some(op) = component.descriptor.operations.get_mut(&question) {
                op.registered_operation = None;
                op.committed_result_schema = None;
            }
            component
        })
        .collect();
    let manifest = manifest.canonical_bytes();
    fs::write(path, &manifest)?;
    let path = dir.join(GRANTS_FILE_NAME);
    let mut grants: EdgeGrants = serde_json::from_slice(&fs::read(&path)?)?;
    for operations in grants.roles.values_mut() {
        operations.remove(question.as_str());
    }
    let grants = canonical_json_bytes(&json!(grants));
    fs::write(path, &grants)?;
    let path = dir.join(BUNDLE_FILE_NAME);
    let mut bundle: EdgeBundle = serde_json::from_slice(&fs::read(&path)?)?;
    bundle.manifest = bytes_sha256(&manifest);
    bundle.grants = bytes_sha256(&grants);
    let bytes = canonical_json_bytes(&json!(bundle));
    fs::write(path, &bytes)?;
    Ok(bytes_sha256(&bytes))
}
