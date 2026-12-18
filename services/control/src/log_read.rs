//! Query already downloaded collector files in a private DuckDB process.

use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::PermissionsExt as _,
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

#[derive(Debug)]
pub struct Settings {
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
            deadline: Duration::from_secs(45),
            memory_mib: 512,
            threads: 2,
            spill_mib: 1024,
            max_rows: 1000,
            response_bytes: 16 << 20,
            binary: "/usr/local/bin/duckdb".into(),
            script: "/etc/wamn/log_read.sql".into(),
        }
    }
}

#[derive(Debug)]
pub struct Query<'a> {
    pub org: &'a str,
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
    fn parameters(&self, settings: &Settings) -> Value {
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
            "org": self.org, "env": self.env, "project": self.project, "app": self.app,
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

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    Busy,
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
    pub async fn read(&self, root: &Path, query: &Query<'_>, files: &[PathBuf]) -> Outcome {
        if files.is_empty() {
            return Outcome::Rows(Vec::new());
        }
        let Ok(permit) = Arc::clone(&self.permit).try_acquire_owned() else {
            return Outcome::Refused(Refusal::Busy);
        };
        let deadline = Instant::now() + self.settings.deadline;
        let params = query.parameters(&self.settings);
        let mut request =
            match Request::start(root, files, &params, &self.settings, permit, deadline) {
                Ok(request) => request,
                Err(reason) => return Outcome::Refused(reason),
            };
        let limit = self.settings.response_bytes;
        let (mut send, receive) = oneshot::channel();
        // The task survives caller cancellation until it has reaped the process.
        tokio::spawn(async move {
            let outcome = tokio::select! {
                () = send.closed() => Outcome::Refused(Refusal::ChildFailure),
                result = timeout_at(deadline, output(&mut request.child, limit)) => match result {
                    Ok(Ok(_)) if Instant::now() >= deadline => Outcome::Refused(Refusal::Deadline),
                    Ok(Ok(rows)) => rows,
                    Ok(Err(_)) => Outcome::Refused(Refusal::ChildFailure),
                    Err(_) => Outcome::Refused(Refusal::Deadline),
                },
            };
            let _ = request.child.start_kill();
            let _ = request.child.wait().await;
            drop(request);
            let _ = send.send(outcome);
        });
        receive
            .await
            .unwrap_or(Outcome::Refused(Refusal::ChildFailure))
    }
}

struct Request {
    child: Child,
    _directory: TempDir,
    _permit: OwnedSemaphorePermit,
}

impl Request {
    fn start(
        root: &Path,
        files: &[PathBuf],
        params: &Value,
        settings: &Settings,
        permit: OwnedSemaphorePermit,
        deadline: Instant,
    ) -> Result<Self, Refusal> {
        let directory = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(root)
            .map_err(|_| Refusal::ChildFailure)?;
        let data = directory.path().join("data");
        fs::create_dir(&data).map_err(|_| Refusal::ChildFailure)?;
        for (index, path) in files.iter().enumerate() {
            if Instant::now() >= deadline {
                return Err(Refusal::Deadline);
            }
            fs::rename(path, data.join(format!("{index}.jsonl.gz")))
                .map_err(|_| Refusal::UnreadableObject)?;
        }
        fs::write(directory.path().join("params.json"), params.to_string())
            .map_err(|_| Refusal::ChildFailure)?;
        let child = Command::new(&settings.binary)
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
            .map_err(|_| Refusal::ChildFailure)?;
        Ok(Self {
            child,
            _directory: directory,
            _permit: permit,
        })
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
