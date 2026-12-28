//! Inspect or change pending requests through the running edge or its store.

use crate::{status, store::EdgeStore};
use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};
use sqlx::Row as _;
use std::fmt::Write as _;
use std::path::Path;

pub const USAGE: &str = "wamn-edge [--config <path>] requests {list [--failed] | retry <id> | retry --all | delete <id>}";

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    List { failed: bool },
    Retry { id: i64 },
    RetryAll {},
    Delete { id: i64 },
}

pub(crate) enum Answer {
    Output(String),
    Missing(String),
}

impl Command {
    /// Parse a requests command before opening the configuration or store.
    ///
    /// # Errors
    /// Returns usage information for an invalid command.
    pub fn parse(args: &[String]) -> anyhow::Result<Self> {
        match args {
            [cmd] if cmd == "list" => Ok(Self::List { failed: false }),
            [cmd, flag] if cmd == "list" && flag == "--failed" => Ok(Self::List { failed: true }),
            [cmd, flag] if cmd == "retry" && flag == "--all" => Ok(Self::RetryAll {}),
            [cmd, id] if cmd == "retry" => Ok(Self::Retry {
                id: id.parse().context(USAGE)?,
            }),
            [cmd, id] if cmd == "delete" => Ok(Self::Delete {
                id: id.parse().context(USAGE)?,
            }),
            _ => bail!(USAGE),
        }
    }

    /// Use the running edge when available.
    ///
    /// # Errors
    /// Fails for an unavailable store, a communication error or a missing row.
    pub async fn run(self, db: &Path) -> anyhow::Result<String> {
        use std::io::ErrorKind;
        let path = status::socket_path(db)?;
        match tokio::net::UnixStream::connect(&path).await {
            Ok(stream) => return status::requests(stream, &self).await,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) => {}
            Err(error) => {
                return Err(error).with_context(|| format!("connect to {}", path.display()));
            }
        }
        let store = EdgeStore::open(db).await.map_err(|error| {
            if matches!(error.downcast_ref::<std::fs::TryLockError>(), Some(std::fs::TryLockError::WouldBlock)) {
                error.context("the edge is starting or stopping, or another requests command holds the file. Try again")
            } else {
                error.context(format!("open {}", db.display()))
            }
        })?;
        let closed = store.closed();
        let result = execute(self, &store, |_| {}).await;
        drop(store);
        closed.wait().await?;
        match result? {
            Answer::Output(text) => Ok(text),
            Answer::Missing(message) => bail!(message),
        }
    }
}

pub(crate) async fn execute(
    command: Command,
    store: &EdgeStore,
    wake: impl Fn(Option<&str>),
) -> anyhow::Result<Answer> {
    let pool = store.pool();
    match command {
        Command::List { failed } => {
            let rows = sqlx::query(
                "SELECT id,coalesce(connection,''),method,path,created_at,attempts,next_attempt_at,
                        coalesce(last_error,'')
                 FROM pending_request WHERE failed=1 OR NOT ? ORDER BY id",
            )
            .bind(failed)
            .fetch_all(pool)
            .await?;
            let mut output = String::from(
                "id\tconnection\tmethod\tpath\tcreated_at\tattempts\tnext_attempt_at\tlast_error\n",
            );
            for row in rows {
                let text = |column: usize| -> sqlx::Result<String> {
                    Ok(row
                        .try_get::<&str, _>(column)?
                        .replace(['\t', '\n', '\r'], " "))
                };
                writeln!(
                    output,
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    row.try_get::<i64, _>(0)?,
                    text(1)?,
                    text(2)?,
                    text(3)?,
                    text(4)?,
                    row.try_get::<i64, _>(5)?,
                    text(6)?,
                    text(7)?
                )?;
            }
            Ok(Answer::Output(output))
        }
        Command::Retry { .. } | Command::RetryAll {} => {
            let id = if let Command::Retry { id } = command {
                Some(id)
            } else {
                None
            };
            let connections = sqlx::query_scalar::<_, Option<String>>(
                "UPDATE pending_request SET attempts=0,failed=0,next_attempt_at=?1
                 WHERE failed=1 AND (?2 IS NULL OR id=?2) RETURNING connection",
            )
            .bind(crate::pending::timestamp(chrono::Utc::now()))
            .bind(id)
            .fetch_all(pool)
            .await?;
            if let Some(id) = id
                && connections.is_empty()
            {
                return Ok(Answer::Missing(format!("no failed request {id}")));
            }
            for connection in &connections {
                wake(connection.as_deref());
            }
            Ok(Answer::Output(format!(
                "queued {} for retry\n",
                connections.len()
            )))
        }
        Command::Delete { id } => {
            let changed = sqlx::query("DELETE FROM pending_request WHERE id=?")
                .bind(id)
                .execute(pool)
                .await?
                .rows_affected();
            if changed == 0 {
                return Ok(Answer::Missing(format!("unknown request {id}")));
            }
            Ok(Answer::Output(format!("deleted request {id}\n")))
        }
    }
}
