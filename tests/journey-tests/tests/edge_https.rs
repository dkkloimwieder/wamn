//! Serial readings reach the platform over HTTPS and the deployed app prints through the edge.
mod common;

use anyhow::{Context as _, Result, ensure};
use common::{
    Org,
    cluster_support::NATS,
    host::{self, FIXTURE},
};
use http_body_util::{BodyExt as _, Empty};
use hyper::{Request, body::Bytes};
use hyper_util::rt::TokioIo;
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
    io::AsyncReadExt as _,
    net::{TcpStream, UnixStream},
    process::Command,
    task::JoinSet,
    time::{sleep, timeout},
};
use uuid::Uuid;
use wamn_digest::bytes_sha256;
use wamn_edge_document::edge_bundle::BUNDLE_FILE_NAME;

const CALLER: &str = "edge-caller";
const EDGE_WAIT: Duration = Duration::from_secs(45);

common::journey! {
    async fn edge_https() -> anyhow::Result<()> {
        let source = host::fixture();
        let env = Org::create().await?.apply_without_grant_cache(FIXTURE).await?;
        let caller = common::request::fixture("edge_caller");
        host::reapply(&env, |file| host::declare(file, CALLER)).await?;
        env.deploy(&source, FIXTURE).await?;
        env.deploy(&caller, CALLER).await?;
        let org = &env.org;
        let api = env.app_api_url(FIXTURE)?;
        common::prepare_caller_role(org, &env.triple, &env.file, &source).await?;
        let caller_api = env.app_api_url(CALLER)?;
        let (_, bearer) = common::prepare_caller(org, &env.triple, &env.file, &caller).await?;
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
        let bundle = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/target/wamn/edge-device");
        let digest = bytes_sha256(&fs::read(bundle.join(BUNDLE_FILE_NAME)).context("Run `cargo xtask prepare-tests` first.")?);
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
        grantpt(&controller)?;
        unlockpt(&controller)?;
        let device = ptsname(&controller, Vec::new())?.into_string()?;
        let mut serial = File::from(controller);
        let printer = TcpListener::bind("127.0.0.1:0")?;
        printer.set_nonblocking(true)?;
        let config = dir.join("edge.toml");
        let url = api.replacen("http://", "https://", 1);
        let settings = format!(
            r#"
[target]
org = "{org_name}"
project = "{project}"
env = "{environment}"
[release]
dir = "{bundle}"
digest = "{digest}"
[store]
db = "{root}/edge.db"
[platform]
role = "admin"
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
address = "{printer_address}"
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
            org_name = env.triple.org,
            project = env.triple.project,
            environment = env.triple.env,
            bundle = bundle.display(),
            printer_address = printer.local_addr()?,
            root = dir.display(),
            principal = Uuid::new_v4()
        );
        let program = org.cluster.outputs.wamn.with_file_name("wamn-edge");
        let start = || {
            Command::new(&program)
                .kill_on_drop(true)
                .arg("--config")
                .arg(&config)
                .spawn()
        };
        let socket = dir.join("edge.db.sock");

        // First the device loop publishes each reading as a topic message.
        fs::write(&config, settings.replace("reading-send-http", "reading-publish-http"))?;
        let mut edge = start()?;
        wait(&mut edge, &socket, |s| s["platform"]["up"] == true).await?;
        published(db, &mut serial).await?;
        edge.kill().await?;

        fs::write(&config, &settings)?;
        let mut edge = start()?;
        let initial = wait(&mut edge, &socket, |s| s["platform"]["up"] == true).await?;
        let connected = initial["platform"]["last_success"].as_str().context("first connection")?;
        let mut status = std::process::Command::new(&program);
        status.arg("--config").arg(&config).arg("status");
        ensure!(common::run(status).await?.lines().any(|line| line == "platform.up\ttrue"),
            "edge status did not report a platform connection");

        let client = common::https_client(&ca, gateway)?;
        let endpoint = format!("{}/label/print", caller_api.replacen("http://", "https://", 1));
        let print = async |id: Uuid, text: &str| -> Result<Value> {
            let request_id = Uuid::new_v4();
            let body = json!([{"request_id": request_id, "value": {
                "device": "scale", "print_id": id, "text": text
            }}]);
            let request = Request::post(&endpoint)
                .header("authorization", format!("Bearer {bearer}"))
                .header("content-type", "application/json")
                .body(Bytes::from(body.to_string()))?;
            let response = client.send(request).await?;
            ensure!(response.status == 200, "print route returned {}", response.status);
            let mut answer: Value = serde_json::from_slice(&response.body().await?)?;
            ensure!(answer[0]["request_id"] == json!(request_id), "wrong app request id");
            Ok(answer[0].take())
        };
        // On startup and reconnect, "up" can precede the server processing the subscription.
        let print_when_ready = async |id: Uuid, text: &str| -> Result<Value> {
            timeout(EDGE_WAIT, async {
                loop {
                    let answer = print(id, text).await?;
                    if answer["error"]["code"] != "transport" {
                        return Ok(answer);
                    }
                    sleep(Duration::from_millis(200)).await;
                }
            }).await.context("waiting for the device subscription")?
        };
        let id = Uuid::new_v4();
        let text = Uuid::new_v4().to_string();
        ensure!(print(id, &text).await?["error"]["code"] == "authority_denied", "expected app refusal");
        no_print(&printer)?;
        let mut allow = org.command().await?;
        device_command(&mut allow, "allow-app");
        allow.args(["--app", CALLER]);
        common::run(allow).await?;
        let answer = print_when_ready(id, &text).await?;
        printed(&printer, &answer, id, &text).await?;
        ensure!(print(id, &text).await?["value"] == answer["value"], "print replay changed");
        no_print(&printer)?;

        relay.shutdown().await;
        wait(&mut edge, &socket, |s| s["platform"]["up"] == false).await?;
        let first = Uuid::new_v4().to_string();
        writeln!(serial, "{first}")?;
        delivered(db, &first).await?;
        wait(&mut edge, &socket, |s| readings(s, true, 0)).await?;
        let next = Uuid::new_v4();
        let next_text = Uuid::new_v4().to_string();
        let offline = timeout(wamn_app::MAX_HOST_CALL_DURATION / 2, print(next, &next_text))
            .await.context("disconnected call did not fail promptly")??;
        ensure!(offline["error"]["code"] == "transport", "expected a disconnected device");
        relay.spawn(forward(listener, gateway));
        wait(&mut edge, &socket, |s| {
            let platform = &s["platform"];
            platform["up"] == true && platform["last_success"].as_str().is_some_and(|t| t > connected)
        }).await?;
        let answer = print_when_ready(next, &next_text).await?;
        printed(&printer, &answer, next, &next_text).await?;
        let token = fs::read_to_string(&pat)?;
        fs::write(&pat, "bad-token")?;
        let second = Uuid::new_v4().to_string();
        writeln!(serial, "{second}")?;
        wait(&mut edge, &socket, |s| readings(s, false, 1)).await?;
        ensure!(
            rows(db, &second).await? == 0,
            "bad token created a counter"
        );
        fs::write(pat, &token)?;
        wait(&mut edge, &socket, |s| readings(s, true, 0)).await?;
        delivered(db, &second).await?;
        for label in [&first, &second] {
            ensure!(rows(db, label).await? == 1, "expected one counter per reading");
        }
        let mut revoke = org.command().await?;
        device_command(&mut revoke, "revoke");
        common::run(revoke).await?;
        ensure!(print(Uuid::new_v4(), &text).await?["error"]["code"] == "unbound", "expected revoked device refusal");
        no_print(&printer)?;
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
        ensure!(rows(db, &refused).await? == 0, "revoked device created a counter");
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
    timeout(EDGE_WAIT, async {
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

async fn rows(db: &mut sqlx::PgConnection, label: &str) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM inventory.counter WHERE label = $1")
            .bind(label)
            .fetch_one(db)
            .await?,
    )
}

async fn delivered(db: &mut sqlx::PgConnection, label: &str) -> Result<()> {
    timeout(Duration::from_secs(45), async {
        loop {
            if rows(db, label).await? > 0 {
                return Ok(());
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("waiting for a counter")?
}

/// Publish a reading until the handler stores it. The handler receives no message from
/// before its consumer exists.
async fn published(db: &mut sqlx::PgConnection, serial: &mut File) -> Result<()> {
    let frame = Uuid::new_v4().to_string();
    let source: (Option<String>, Option<String>) = timeout(EDGE_WAIT, async {
        loop {
            writeln!(serial, "{frame}")?;
            sleep(Duration::from_secs(1)).await;
            let row = sqlx::query_as(
                "SELECT app, device FROM inventory.topic_message
                 WHERE body::jsonb ->> 'frame' = $1 LIMIT 1",
            )
            .bind(&frame)
            .fetch_optional(&mut *db)
            .await?;
            if let Some(row) = row {
                return anyhow::Ok(row);
            }
        }
    })
    .await
    .context("waiting for the reading of the device")??;
    ensure!(
        source == (None, Some("scale".into())),
        "unexpected message source: {source:?}"
    );
    Ok(())
}

// Each TCP write opens a connection and finishes before the device answers.
fn no_print(printer: &TcpListener) -> Result<()> {
    ensure!(
        matches!(printer.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock),
        "unexpected printer connection"
    );
    Ok(())
}

async fn printed(printer: &TcpListener, answer: &Value, id: Uuid, text: &str) -> Result<()> {
    let value = &answer["value"];
    ensure!(value["status"] == 200, "edge print failed");
    let body: Value =
        serde_json::from_str(value["body"].as_str().context("missing print answer")?)?;
    ensure!(
        body[0]["request_id"] == json!(id) && body[0]["value"]["sent"] == true,
        "device did not confirm print"
    );
    let (stream, _) = printer.accept().context("missing printer connection")?;
    stream.set_nonblocking(true)?;
    let mut stream = TcpStream::from_std(stream)?;
    let mut bytes = Vec::new();
    timeout(
        wamn_app::MAX_HOST_CALL_DURATION,
        stream.read_to_end(&mut bytes),
    )
    .await??;
    ensure!(bytes == text.as_bytes(), "printer received different bytes");
    no_print(printer)
}
