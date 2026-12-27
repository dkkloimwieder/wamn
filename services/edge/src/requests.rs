//! Inspect or change pending requests while the edge is stopped.

use crate::store::EdgeStore;
use anyhow::{Context as _, bail, ensure};
use sqlx::Row as _;
use std::fmt::Write as _;
use std::path::Path;

pub const USAGE: &str = "wamn-edge [--config <path>] requests {list [--failed] | retry <id> | retry --all | delete <id>}";

/// Run a request command with exclusive access to the run-state file.
///
/// # Errors
/// Fails for invalid arguments, an unavailable store or an unknown request.
pub async fn run(args: &[String], db: &Path) -> anyhow::Result<String> {
    let store = EdgeStore::open(db).await.with_context(|| {
        format!(
            "open {}; stop the edge first, because a running edge holds the file",
            db.display()
        )
    })?;
    let closed = store.closed();
    let result = execute(args, &store).await;
    drop(store);
    closed.wait().await.and(result)
}

async fn execute(args: &[String], store: &EdgeStore) -> anyhow::Result<String> {
    let pool = store.pool();
    match args {
        [command, options @ ..] if command == "list" => {
            let failed = match options {
                [] => false,
                [flag] if flag == "--failed" => true,
                _ => bail!(USAGE),
            };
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
            Ok(output)
        }
        [command, arg] if command == "retry" => {
            let id = if arg == "--all" {
                None
            } else {
                Some(arg.parse::<i64>().context(USAGE)?)
            };
            let changed = sqlx::query(
                "UPDATE pending_request SET attempts=0,failed=0,next_attempt_at=?
                 WHERE failed=1 AND (? IS NULL OR id=?)",
            )
            .bind(crate::pending::timestamp(chrono::Utc::now()))
            .bind(id)
            .bind(id)
            .execute(pool)
            .await?
            .rows_affected();
            ensure!(id.is_none() || changed == 1, "no failed request {arg}");
            Ok(format!("queued {changed} for retry\n"))
        }
        [command, arg] if command == "delete" => {
            let changed = sqlx::query("DELETE FROM pending_request WHERE id=?")
                .bind(arg.parse::<i64>().context(USAGE)?)
                .execute(pool)
                .await?
                .rows_affected();
            ensure!(changed == 1, "unknown request {arg}");
            Ok(format!("deleted request {arg}\n"))
        }
        _ => bail!(USAGE),
    }
}
