//! The edge's durable claims and samples in one SQLx SQLite file.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqliteLockingMode, SqlitePoolOptions,
    SqliteSynchronous,
};
use sqlx::{AssertSqlSafe, Row as _, SqlitePool};
use tokio::sync::Mutex;

const SCHEMA_VERSION: i64 = 2;
const SCHEMA: &str = "
CREATE TABLE claim (
    id INTEGER PRIMARY KEY,
    partition TEXT NOT NULL,
    operation TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request BLOB NOT NULL,
    begun_at INTEGER NOT NULL,
    outcome TEXT,
    UNIQUE (partition, operation, idempotency_key)
) STRICT;
CREATE TABLE sample (
    id INTEGER PRIMARY KEY,
    sample_key TEXT NOT NULL UNIQUE,
    claim_id INTEGER NOT NULL UNIQUE REFERENCES claim (id) ON DELETE CASCADE,
    captured_at TEXT NOT NULL,
    body TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    refused_at INTEGER,
    CHECK (refused_at IS NULL OR last_error IS NOT NULL)
) STRICT;
";

#[derive(Debug)]
struct Writer {
    pool: SqlitePool,
    revision_id: uuid::Uuid,
    completed_claims: Mutex<u64>,
    // Keep process ownership even while SQLx replaces a failed connection.
    ownership: Arc<std::fs::File>,
    closed: tokio::sync::watch::Sender<()>,
}

/// One file and one writer, shared by HTTP and device operations.
#[derive(Debug, Clone)]
pub struct EdgeStore {
    writer: Arc<Writer>,
}

/// Wait for all store owners and the SQLite connection to close.
#[derive(Debug)]
pub struct StoreClosed {
    task: tokio::task::JoinHandle<()>,
}

impl StoreClosed {
    /// Wait up to the host call deadline. The close continues after a timeout.
    pub async fn wait(self) -> anyhow::Result<()> {
        tokio::time::timeout(wamn_app::MAX_HOST_CALL_DURATION, self.task)
            .await
            .context("timed out waiting for edge storage to close")?
            .context("edge storage close task failed")
    }
}

/// The result of claiming a partition, operation and caller key.
#[derive(Debug)]
pub enum Claim {
    New(i64),
    Finished(String),
    InProgress,
    OutcomeUnknown,
    Conflict,
}

impl EdgeStore {
    /// Open the file exclusively and initialize the schema for a new database.
    pub async fn open(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref();
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        let ownership = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .context("open edge storage ownership")?;
        ownership
            .try_lock()
            .context("edge storage is already in use")?;
        // Keep the platform's file creation mode.
        drop(
            File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
                .context("create edge storage")?,
        );
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    sqlx::raw_sql("BEGIN EXCLUSIVE; COMMIT;")
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(path)
                    .journal_mode(SqliteJournalMode::Wal)
                    .synchronous(SqliteSynchronous::Full)
                    .locking_mode(SqliteLockingMode::Exclusive)
                    .busy_timeout(Duration::ZERO),
            )
            .await
            .context("open edge storage")?;
        let initialized = async {
            let mut transaction = pool.begin().await?;
            let version: i64 = sqlx::query_scalar("PRAGMA user_version")
                .fetch_one(&mut *transaction)
                .await?;
            if version != SCHEMA_VERSION {
                // SQLite gives both new databases and old unversioned databases version zero.
                let empty = version == 0
                    && sqlx::query_scalar::<_, bool>(
                        "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)",
                    )
                    .fetch_one(&mut *transaction)
                    .await?;
                anyhow::ensure!(empty, "unsupported edge storage schema version {version}");
                sqlx::raw_sql(SCHEMA).execute(&mut *transaction).await?;
                // The statement uses only the compiled schema version.
                sqlx::query(AssertSqlSafe(format!(
                    "PRAGMA user_version = {SCHEMA_VERSION}"
                )))
                .execute(&mut *transaction)
                .await?;
            }
            transaction.commit().await?;
            anyhow::Ok(())
        }
        .await;
        if let Err(error) = initialized {
            pool.close().await;
            return Err(error);
        }
        Ok(Self {
            writer: Arc::new(Writer {
                pool,
                revision_id: uuid::Uuid::new_v4(),
                completed_claims: Mutex::new(0),
                ownership: Arc::new(ownership),
                closed: tokio::sync::watch::Sender::new(()),
            }),
        })
    }

    /// Start closing the pool when the last store owner drops.
    pub fn closed(&self) -> StoreClosed {
        let mut owners = self.writer.closed.subscribe();
        let pool = self.writer.pool.clone();
        let ownership = Arc::clone(&self.writer.ownership);
        StoreClosed {
            task: tokio::spawn(async move {
                let _ = owners.changed().await;
                pool.close().await;
                drop(ownership);
            }),
        }
    }

    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.writer.pool
    }

    /// Commit the claim before entering the application.
    pub async fn claim(
        &self,
        partition: &wamn_registry::OrgId,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
        request: &[u8],
    ) -> anyhow::Result<Claim> {
        let mut transaction = self.pool().begin().await?;
        // Retention far exceeds the maximum call duration, so late completion cannot
        // update a replacement claim. Unfinished claims never hold samples.
        sqlx::query("DELETE FROM claim WHERE outcome IS NULL AND begun_at < ?")
            .bind(now_ms()?.saturating_sub(30 * 24 * 60 * 60 * 1000))
            .execute(&mut *transaction)
            .await?;
        // This first write serializes claims before their lookup.
        let inserted = sqlx::query("INSERT INTO claim (partition, operation, idempotency_key, request, begun_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (partition, operation, idempotency_key) DO NOTHING")
            .bind(partition.as_str()).bind(log_operation(operation.as_str())).bind(key).bind(request).bind(now_ms()?)
            .execute(&mut *transaction).await?;
        let result = if inserted.rows_affected() == 1 {
            Claim::New(inserted.last_insert_rowid())
        } else {
            let row = sqlx::query("SELECT request, outcome, begun_at FROM claim WHERE partition = ? AND operation = ? AND idempotency_key = ?")
                .bind(partition.as_str()).bind(log_operation(operation.as_str())).bind(key).fetch_one(&mut *transaction).await?;
            if row.get::<Vec<u8>, _>(0) != request {
                Claim::Conflict
            } else if let Some(outcome) = row.get::<Option<String>, _>(1) {
                Claim::Finished(outcome)
            } else if now_ms()?.saturating_sub(row.get(2))
                > i64::try_from(wamn_app::MAX_HOST_CALL_DURATION.as_millis())?
            {
                Claim::OutcomeUnknown
            } else {
                Claim::InProgress
            }
        };
        transaction.commit().await?;
        Ok(result)
    }

    /// Complete once. A device sample shares this transaction with its outcome.
    pub(crate) async fn complete(
        &self,
        id: i64,
        outcome: &str,
        sample: Option<(&str, &serde_json::Value)>,
    ) -> anyhow::Result<()> {
        let mut transaction = self.pool().begin().await?;
        let changed = sqlx::query("UPDATE claim SET outcome = ? WHERE id = ? AND outcome IS NULL")
            .bind(outcome)
            .bind(id)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
        anyhow::ensure!(changed == 1, "claim {id} is not open");
        if let Some((captured_at, body)) = sample {
            sqlx::query("INSERT INTO sample (sample_key, claim_id, captured_at, body) SELECT idempotency_key, id, ?, ? FROM claim WHERE id = ?")
                .bind(captured_at).bind(serde_json::to_string(body)?).bind(id).execute(&mut *transaction).await?;
        }
        // Finish the commit and publish its revision even if the caller stops waiting.
        let writer = Arc::clone(&self.writer);
        tokio::spawn(async move {
            let mut completed_claims = writer.completed_claims.lock().await;
            transaction.commit().await?;
            *completed_claims += 1;
            Ok(())
        })
        .await?
    }

    pub(crate) async fn release(&self, id: i64) -> anyhow::Result<()> {
        let changed = sqlx::query("DELETE FROM claim WHERE id = ? AND outcome IS NULL")
            .bind(id)
            .execute(self.pool())
            .await?
            .rows_affected();
        anyhow::ensure!(changed == 1, "claim {id} is not open");
        Ok(())
    }

    pub(crate) async fn revision(&self) -> String {
        let count = *self.writer.completed_claims.lock().await;
        format!("{}-{count}", self.writer.revision_id)
    }
}

pub(crate) fn log_operation(operation: &str) -> &str {
    operation
        .split_once('@')
        .map_or(operation, |(operation, _)| operation)
}

pub(crate) fn now_ms() -> anyhow::Result<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::SampleStore;
    use serde_json::json;

    #[tokio::test]
    async fn claims_isolate_operations_and_partitions_and_complete_with_samples() {
        let directory = std::env::temp_dir().join(format!("edge-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("edge.db");
        let store = EdgeStore::open(&path).await.unwrap();
        let initial_revision = store.revision().await;
        let (revision_id, count) = initial_revision.rsplit_once('-').unwrap();
        assert_eq!(count, "0");
        let closed = store.closed();
        assert!(EdgeStore::open(&path).await.is_err());
        store.pool().acquire().await.unwrap().close().await.unwrap();
        assert!(EdgeStore::open(&path).await.is_err());
        // A replacement must hold the exclusive lock before it enters the pool.
        drop(store.pool().acquire().await.unwrap());
        assert!(EdgeStore::open(&path).await.is_err());
        let Claim::New(id) = store
            .claim(
                &"partition".parse().unwrap(),
                &"sample:device/read@1".parse().unwrap(),
                "key",
                &[1],
            )
            .await
            .unwrap()
        else {
            panic!("new key is claimable");
        };
        assert!(matches!(
            store
                .claim(
                    &"partition".parse().unwrap(),
                    &"sample:device/read@2".parse().unwrap(),
                    "key",
                    &[1]
                )
                .await
                .unwrap(),
            Claim::InProgress
        ));
        assert!(matches!(
            store
                .claim(
                    &"partition".parse().unwrap(),
                    &"sample:device/read@1".parse().unwrap(),
                    "key",
                    &[2]
                )
                .await
                .unwrap(),
            Claim::Conflict
        ));
        let Claim::New(other_id) = store
            .claim(
                &"partition".parse().unwrap(),
                &"sample:device/other@1".parse().unwrap(),
                "key",
                &[1],
            )
            .await
            .unwrap()
        else {
            panic!("another operation can claim the key");
        };
        assert!(matches!(
            store
                .claim(
                    &"other".parse().unwrap(),
                    &"sample:device/read@1".parse().unwrap(),
                    "key",
                    &[1]
                )
                .await
                .unwrap(),
            Claim::New(_)
        ));
        let body = json!({"reading": 12.5});
        store
            .complete(id, "key", Some(("capture", &body)))
            .await
            .unwrap();
        // A duplicate sample key must undo the second operation's completed outcome.
        assert!(
            store
                .complete(other_id, "key", Some(("capture", &body)))
                .await
                .is_err()
        );
        assert!(matches!(
            store
                .claim(
                    &"partition".parse().unwrap(),
                    &"sample:device/other@1".parse().unwrap(),
                    "key",
                    &[1]
                )
                .await
                .unwrap(),
            Claim::InProgress
        ));
        assert!(
            store
                .complete(id, "key", Some(("capture", &body)))
                .await
                .is_err()
        );
        assert_eq!(store.revision().await, format!("{revision_id}-1"));
        drop(store);
        closed.wait().await.unwrap();
        let reopened = EdgeStore::open(&path).await.unwrap();
        let closed = reopened.closed();
        let Claim::Finished(key) = reopened
            .claim(
                &"partition".parse().unwrap(),
                &"sample:device/read@1".parse().unwrap(),
                "key",
                &[1],
            )
            .await
            .unwrap()
        else {
            panic!("durable outcome replays");
        };
        assert_eq!(key, "key");
        let samples = SampleStore::new(reopened.clone());
        let pending = samples.pending(10).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].sample_key, key);
        assert_eq!(pending[0].body["reading"].as_f64(), Some(12.5));
        let revision = reopened.revision().await;
        let (reopened_id, count) = revision.rsplit_once('-').unwrap();
        assert_ne!(reopened_id, revision_id);
        assert_eq!(count, "0");
        samples.forwarded(&key).await.unwrap();
        assert_eq!(reopened.revision().await, revision);
        drop(samples);
        drop(reopened);
        closed.wait().await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
