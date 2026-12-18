//! Select and query collector files in a private DuckDB process.

mod archive;

pub use archive::LogStore;

use std::{
    collections::BTreeMap,
    fs, io,
    num::NonZeroUsize,
    os::unix::fs::{DirBuilderExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::AsyncReadExt as _,
    process::{Child, Command},
    sync::{OwnedSemaphorePermit, Semaphore, oneshot},
    time::{Instant, timeout_at},
};
use wamn_log_event::Severity;

pub const LOG_READ_DIR: &str = "log-read";

#[derive(Debug)]
pub struct Settings {
    pub max_files: usize,
    pub stored_bytes: u64,
    pub max_range: chrono::TimeDelta,
    pub downloads: NonZeroUsize,
    pub deadline: Duration,
    pub memory_mib: u32,
    pub threads: u32,
    pub spill_mib: u32,
    pub max_rows: u32,
    pub response_bytes: usize,
    pub binary: PathBuf,
    pub script: PathBuf,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_files: 200,
            stored_bytes: 256 << 20,
            max_range: chrono::TimeDelta::days(7),
            downloads: NonZeroUsize::new(4).unwrap(),
            deadline: Duration::from_secs(45),
            memory_mib: 512,
            threads: 2,
            spill_mib: 1024,
            max_rows: 1000,
            // Leave 1 MiB for the native envelope, array separators and incomplete reason.
            response_bytes: 15 << 20,
            binary: "/usr/local/bin/duckdb".into(),
            script: "/etc/wamn/log_read.sql".into(),
        }
    }
}

#[derive(Debug)]
pub struct Query<'a> {
    pub env: &'a str,
    pub project: &'a str,
    pub app: &'a str,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub lowest: Severity,
    pub connection_id: Option<&'a str>,
    pub run: Option<&'a str>,
    pub trace_id: Option<&'a str>,
    pub retention: BTreeMap<Severity, u32>,
    pub now: DateTime<Utc>,
    pub row_limit: u32,
}

impl Query<'_> {
    fn parameters(&self, org: &str, settings: &Settings) -> Value {
        let retention: BTreeMap<_, _> = self
            .retention
            .iter()
            .map(|(level, days)| (level.as_str(), days))
            .collect();
        let severities: Vec<_> = self
            .retention
            .range(self.lowest..)
            .map(|(level, _)| level.as_str())
            .collect();
        json!({
            "org": org, "env": self.env, "project": self.project, "app": self.app,
            "start": self.start, "end": self.end, "now": self.now,
            "connection_id": self.connection_id, "run": self.run, "trace_id": self.trace_id,
            "retention": retention, "severities": severities,
            "all_severities": Severity::ALL.map(Severity::as_str),
            "row_limit": self.row_limit.min(settings.max_rows),
            "memory": format!("{}MiB", settings.memory_mib),
            "threads": settings.threads, "spill": format!("{}MiB", settings.spill_mib),
        })
    }
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    Busy,
    NoStore,
    RangeLimit,
    FileLimit,
    ByteLimit,
    AccessDenied,
    NotFound,
    StoreOther,
    Deadline,
    UnreadableObject,
    ResourceLimit,
    ChildFailure,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Incomplete {
    ResponseLimit,
}

#[derive(PartialEq, Eq)]
pub enum Outcome {
    Rows(Vec<Value>),
    Incomplete(Vec<Value>, Incomplete),
    Refused(Refusal),
}

// Keep event contents out of diagnostics.
impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rows(rows) => f.debug_tuple("Rows").field(&rows.len()).finish(),
            Self::Incomplete(rows, reason) => f
                .debug_tuple("Incomplete")
                .field(&rows.len())
                .field(reason)
                .finish(),
            Self::Refused(reason) => f.debug_tuple("Refused").field(reason).finish(),
        }
    }
}

#[derive(Debug)]
pub struct Reader {
    pub settings: Settings,
    permit: Arc<Semaphore>,
}

impl Reader {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            permit: Arc::new(Semaphore::new(1)),
        }
    }

    /// Takes ownership of the files as they move into the request directory.
    pub async fn read(
        &self,
        root: &Path,
        query: &Query<'_>,
        org: &str,
        files: &[PathBuf],
    ) -> Outcome {
        if files.is_empty() {
            return Outcome::Rows(Vec::new());
        }
        let request = match self.admit(root) {
            Ok(request) => request,
            Err(reason) => return Outcome::Refused(reason),
        };
        for (index, path) in files.iter().enumerate() {
            if Instant::now() >= request.deadline {
                return Outcome::Refused(Refusal::Deadline);
            }
            if fs::rename(path, request.file(index)).is_err() {
                return Outcome::Refused(Refusal::UnreadableObject);
            }
        }
        self.run(request, query, org).await
    }

    fn admit(&self, root: &Path) -> Result<Request, Refusal> {
        let permit = Arc::clone(&self.permit)
            .try_acquire_owned()
            .map_err(|_| Refusal::Busy)?;
        let deadline = Instant::now() + self.settings.deadline;
        let root = root.join(LOG_READ_DIR);
        if let Err(error) = fs::remove_dir_all(&root)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(Refusal::ChildFailure);
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .map_err(|_| Refusal::ChildFailure)?;
        let directory = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(root)
            .map_err(|_| Refusal::ChildFailure)?;
        fs::create_dir(directory.path().join("data")).map_err(|_| Refusal::ChildFailure)?;
        Ok(Request {
            directory,
            _permit: permit,
            deadline,
        })
    }

    async fn run(&self, request: Request, query: &Query<'_>, org: &str) -> Outcome {
        let deadline = request.deadline;
        let params = query.parameters(org, &self.settings);
        let mut child = match request.start(&params, &self.settings) {
            Ok(child) => child,
            Err(reason) => return Outcome::Refused(reason),
        };
        let limit = self.settings.response_bytes;
        let (mut send, receive) = oneshot::channel();
        // The task survives caller cancellation until it has reaped the process.
        tokio::spawn(async move {
            let outcome = tokio::select! {
                () = send.closed() => Outcome::Refused(Refusal::ChildFailure),
                result = timeout_at(deadline, output(&mut child, limit)) => match result {
                    Ok(Ok(_)) if Instant::now() >= deadline => Outcome::Refused(Refusal::Deadline),
                    Ok(Ok(rows)) => rows,
                    Ok(Err(_)) => Outcome::Refused(Refusal::ChildFailure),
                    Err(_) => Outcome::Refused(Refusal::Deadline),
                },
            };
            let _ = child.start_kill();
            let _ = child.wait().await;
            drop(request);
            let _ = send.send(outcome);
        });
        receive
            .await
            .unwrap_or(Outcome::Refused(Refusal::ChildFailure))
    }
}

struct Request {
    directory: TempDir,
    _permit: OwnedSemaphorePermit,
    deadline: Instant,
}

impl Request {
    fn file(&self, index: usize) -> PathBuf {
        self.directory
            .path()
            .join("data")
            .join(format!("{index}.jsonl.gz"))
    }

    fn start(&self, params: &Value, settings: &Settings) -> Result<Child, Refusal> {
        let directory = &self.directory;
        fs::write(directory.path().join("params.json"), params.to_string())
            .map_err(|_| Refusal::ChildFailure)?;
        if Instant::now() >= self.deadline {
            return Err(Refusal::Deadline);
        }
        Command::new(&settings.binary)
            .args([
                "-no-init",
                "-batch",
                "-bail",
                "-no-stdin",
                "-no-agent",
                "-jsonlines",
                "-f",
            ])
            .arg(&settings.script)
            .env_clear()
            .current_dir(directory.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Refusal::ChildFailure)
    }
}

#[derive(Deserialize)]
#[serde(tag = "exception_type")]
enum DuckDbError {
    #[serde(rename = "Out of Memory")]
    OutOfMemory,
    #[serde(rename = "Invalid Input")]
    InvalidInput,
    Conversion,
    IO,
    Permission,
}

async fn output(child: &mut Child, limit: usize) -> io::Result<Outcome> {
    let mut stdout = child
        .stdout
        .take()
        .expect("piped stdout")
        .take(limit as u64 + 1);
    let mut stderr = child.stderr.take().expect("piped stderr").take(64 << 10);
    let mut bytes = Vec::new();
    let mut error = Vec::new();
    let (size, ()) = tokio::try_join!(
        async {
            let size = stdout.read_to_end(&mut bytes).await?;
            if size > limit {
                let _ = child.start_kill();
            }
            Ok::<_, io::Error>(size)
        },
        async {
            stderr.read_to_end(&mut error).await?;
            drop(stderr);
            Ok(())
        }
    )?;
    if !child.wait().await?.success() && size <= limit {
        let reason = match serde_json::from_slice::<DuckDbError>(&error) {
            Ok(DuckDbError::OutOfMemory) => Refusal::ResourceLimit,
            Ok(_) => Refusal::UnreadableObject,
            Err(_) => Refusal::ChildFailure,
        };
        return Ok(Outcome::Refused(reason));
    }
    let mut rows = Vec::new();
    let mut encoded = 2; // JSON array brackets
    let mut buffer = Vec::new();
    for row in serde_json::Deserializer::from_slice(&bytes).into_iter::<Value>() {
        let row = match row {
            Ok(row) => row,
            Err(e) if e.is_eof() && size > limit => break,
            Err(e) => return Err(e.into()),
        };
        buffer.clear();
        serde_json::to_writer(&mut buffer, &row)?;
        encoded += buffer.len() + usize::from(!rows.is_empty());
        if encoded > limit {
            return Ok(Outcome::Incomplete(rows, Incomplete::ResponseLimit));
        }
        rows.push(row);
    }
    Ok(if size > limit {
        Outcome::Incomplete(rows, Incomplete::ResponseLimit)
    } else {
        Outcome::Rows(rows)
    })
}
