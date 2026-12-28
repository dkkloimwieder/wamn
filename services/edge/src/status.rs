//! `GET /status` and `POST /requests` serve local commands on a Unix socket beside the run-state file.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::pending::Pending;
use crate::requests::{Answer, Command};

const REQUESTS_PATH: &str = "/requests";
const STATUS_PATH: &str = "/status";
/// How long the server allows for one status or requests connection.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
/// Allow extra time in the socket backlog while the edge starts.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);
/// The wait after a failed accept, so a lack of descriptors does not spin.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// The status socket of the edge whose run-state file is `db`.
pub fn socket_path(db: &Path) -> anyhow::Result<PathBuf> {
    let mut name = db
        .file_name()
        .context("the run-state path has no file name")?
        .to_owned();
    name.push(".sock");
    Ok(run_state_dir(db)?.join(name))
}

/// The absolute directory of the run-state file.
pub(crate) fn run_state_dir(db: &Path) -> anyhow::Result<PathBuf> {
    let mut db = std::path::absolute(db).context("resolve the run-state file path")?;
    anyhow::ensure!(db.pop(), "the run-state file has no directory");
    Ok(db)
}

/// What the status reads, shared with the device loop and senders.
#[derive(Debug, Clone)]
pub(crate) struct Facts {
    pub(crate) platform: Option<watch::Receiver<crate::platform::State>>,
    pub(crate) started_at: String,
    pub(crate) device: Option<(Arc<AtomicU64>, Arc<AtomicU64>)>,
    pub(crate) pending: Arc<Pending>,
}

impl Facts {
    /// The status answer.
    async fn read(&self) -> anyhow::Result<Value> {
        let connections = self.pending.status().await?;
        let topics = self.pending.topics_status().await?;
        let mut platform = json!(self.platform.as_ref().map(|state| json!(&*state.borrow())));
        if let Some(topics) = topics {
            platform["topics"] = topics;
        }
        Ok(json!({
            "platform": platform,
            "started_at": self.started_at,
            "device": self.device.as_ref().map(|(dropped, failed)| {
                json!({
                    "dropped_frames": dropped.load(Ordering::Relaxed),
                    "failed_calls": failed.load(Ordering::Relaxed),
                })
            }),
            "connections": connections,
        }))
    }
}

/// Bind the socket at `path`, before the host takes work, so a failure fails
/// the start. The caller holds the run-state lock, so a socket file left
/// there belongs to a stopped edge, and is removed.
pub(crate) fn bind(path: &Path) -> anyhow::Result<UnixListener> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("remove the old socket {}", path.display()));
        }
    }
    let socket = tokio::net::UnixSocket::new_stream()?;
    socket
        .bind(path)
        .with_context(|| format!("bind the status socket {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(socket.listen(1024)?)
}

/// Serve `listener` until `stopped` turns true.
pub(crate) fn start(
    listener: UnixListener,
    facts: Facts,
    mut stopped: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                _ = stopped.wait_for(|stopped| *stopped) => return,
            };
            let client = match accepted {
                Ok((client, _)) => client,
                Err(error) => {
                    tracing::warn!(%error, "the status socket cannot accept a connection");
                    tokio::time::sleep(ACCEPT_PAUSE).await;
                    continue;
                }
            };
            let facts = facts.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request| {
                    let facts = facts.clone();
                    async move { Ok::<_, Infallible>(answer(&facts, request).await) }
                });
                let served = tokio::time::timeout(
                    CONNECTION_TIMEOUT,
                    hyper::server::conn::http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(client), service),
                );
                if let Ok(Err(error)) = served.await {
                    tracing::debug!(%error, "a status connection failed");
                }
            });
        }
    })
}

async fn answer(facts: &Facts, request: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
    if request.method() == Method::POST && request.uri().path() == REQUESTS_PATH {
        let Ok(body) = Limited::new(request.into_body(), 4096).collect().await else {
            return text(
                StatusCode::BAD_REQUEST,
                "invalid or oversized command\n".into(),
            );
        };
        let Ok(command) = serde_json::from_slice(&body.to_bytes()) else {
            return text(StatusCode::BAD_REQUEST, "invalid requests command\n".into());
        };
        // A disconnect or timeout must not cancel the wake after a retry commits.
        let pending = Arc::clone(&facts.pending);
        let result = tokio::spawn(async move { pending.requests(command).await })
            .await
            .context("run requests command")
            .and_then(std::convert::identity);
        return match result {
            Ok(Answer::Output(output)) => text(StatusCode::OK, output),
            Ok(Answer::Missing(message)) => text(StatusCode::NOT_FOUND, message),
            Err(error) => text(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("storage error: {error:#}"),
            ),
        };
    }
    if request.method() != Method::GET || request.uri().path() != STATUS_PATH {
        return text(StatusCode::NOT_FOUND, "not found\n".to_owned());
    }
    match facts.read().await {
        Ok(status) => {
            let mut response = text(StatusCode::OK, status.to_string());
            response.headers_mut().insert(
                CONTENT_TYPE,
                hyper::header::HeaderValue::from_static("application/json"),
            );
            response
        }
        Err(error) => {
            tracing::warn!(%error, "the status cannot read pending requests");
            text(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the status cannot read pending requests: {error:#}\n"),
            )
        }
    }
}

fn text(status: StatusCode, body: String) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response
}

/// Read the status of the running edge whose run-state file is `db`.
///
/// # Errors
///
/// Fails when no edge serves the socket or when the status request fails or times out.
pub async fn read(db: &Path) -> anyhow::Result<Value> {
    let path = socket_path(db)?;
    let stream = UnixStream::connect(&path).await.with_context(|| {
        format!(
            "connect to {}; the edge serves the status only while it runs",
            path.display()
        )
    })?;
    let request = Request::get(STATUS_PATH)
        .header(HOST, "localhost")
        .body(Full::default())?;
    let body = send(stream, request, false).await?;
    serde_json::from_str(&body).context("parse the status answer")
}

pub(crate) async fn requests(stream: UnixStream, command: &Command) -> anyhow::Result<String> {
    let request = Request::post(REQUESTS_PATH)
        .header(HOST, "localhost")
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(serde_json::to_vec(command)?)))?;
    send(stream, request, !matches!(command, Command::List { .. })).await
}

async fn send(
    stream: UnixStream,
    request: Request<Full<Bytes>>,
    changes_store: bool,
) -> anyhow::Result<String> {
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let exchange = async {
        let response = sender.send_request(request).await?;
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes();
        let body = String::from_utf8(bytes.into())?;
        anyhow::Ok((status, body))
    };
    let result = tokio::time::timeout(CLIENT_TIMEOUT, exchange)
        .await
        .context("timed out waiting for the edge")
        .and_then(std::convert::identity);
    let (status, body) = if changes_store {
        result.context("the result is not known. Check with requests list")?
    } else {
        result?
    };
    anyhow::ensure!(
        status == StatusCode::OK,
        "the edge answered {status}: {}",
        body.trim_end()
    );
    Ok(body)
}

/// The text of one status answer.
pub fn text_of(status: &Value) -> Result<String, std::fmt::Error> {
    let mut output = String::new();
    writeln!(output, "started_at\t{}", plain(&status["started_at"]))?;
    write_fields(&mut output, "device", &status["device"])?;
    write_fields(&mut output, "platform", &status["platform"])?;
    write_fields(&mut output, "connection", &status["connections"])?;
    Ok(output)
}

/// Write one line for each field of `value`, with the names of the outer objects before it.
fn write_fields(output: &mut String, prefix: &str, value: &Value) -> std::fmt::Result {
    for (name, value) in value.as_object().into_iter().flatten() {
        if value.is_object() {
            write_fields(output, &format!("{prefix}.{name}"), value)?;
        } else {
            writeln!(output, "{prefix}.{name}\t{}", plain(value))?;
        }
    }
    Ok(())
}

/// A JSON value as text: a string without its quotes.
fn plain(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}
