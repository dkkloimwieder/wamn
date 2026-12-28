//! The edge's durable claims and pending requests in one SQLx SQLite file.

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

const SCHEMA_VERSION: i64 = 6;
const SCHEMA: &str = "
CREATE TABLE claim (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    partition TEXT NOT NULL,
    operation TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request BLOB NOT NULL,
    begun_at INTEGER NOT NULL,
    outcome TEXT,
    UNIQUE (partition, operation, idempotency_key)
) STRICT;
CREATE INDEX claim_begun_at ON claim(begun_at);
-- A topic message has no connection. Its path is the complete NATS subject.
CREATE TABLE pending_request (
    id INTEGER PRIMARY KEY AUTOINCREMENT, connection TEXT, method TEXT NOT NULL, path TEXT NOT NULL,
    headers TEXT NOT NULL, created_at TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0, next_attempt_at TEXT NOT NULL, last_error TEXT,
    failed INTEGER NOT NULL DEFAULT 0 CHECK (failed IN (0, 1)),
    -- Keep the body last so lists can skip its overflow pages.
    body TEXT NOT NULL
) STRICT;
CREATE INDEX pending_request_next ON pending_request
    (failed, connection, next_attempt_at, created_at);
";

#[derive(Debug)]
struct Writer {
    pool: SqlitePool,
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
            expire(&mut transaction).await?;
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
        expire(&mut transaction).await?;
        let operation = wamn_package::sealed_operation_reference(operation.as_str());
        // This first write serializes claims before their lookup.
        let inserted = sqlx::query("INSERT INTO claim (partition, operation, idempotency_key, request, begun_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (partition, operation, idempotency_key) DO NOTHING")
            .bind(partition.as_str()).bind(operation).bind(key).bind(request).bind(now_ms()?)
            .execute(&mut *transaction).await?;
        let result = if inserted.rows_affected() == 1 {
            Claim::New(inserted.last_insert_rowid())
        } else {
            let row = sqlx::query("SELECT request, outcome, begun_at FROM claim WHERE partition = ? AND operation = ? AND idempotency_key = ?")
                .bind(partition.as_str()).bind(operation).bind(key).fetch_one(&mut *transaction).await?;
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

    /// Complete once.
    pub(crate) async fn complete(&self, id: i64, outcome: &str) -> anyhow::Result<()> {
        let mut transaction = self.pool().begin().await?;
        let changed = sqlx::query("UPDATE claim SET outcome = ? WHERE id = ? AND outcome IS NULL")
            .bind(outcome)
            .bind(id)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
        anyhow::ensure!(changed == 1, "claim {id} is not open");
        transaction.commit().await?;
        Ok(())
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
}

async fn expire(connection: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM claim WHERE begun_at < ?")
        .bind(now_ms()?.saturating_sub(30 * 24 * 60 * 60 * 1000))
        .execute(connection)
        .await?;
    Ok(())
}

pub(crate) fn now_ms() -> anyhow::Result<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn claims_isolate_operations_and_partitions_and_replay_after_restart() {
        let directory = std::env::temp_dir().join(format!("edge-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("edge.db");
        let store = EdgeStore::open(&path).await.unwrap();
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
        let Claim::New(_other_id) = store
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
        store.complete(id, "key").await.unwrap();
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
        assert!(store.complete(id, "key").await.is_err());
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
        drop(reopened);
        closed.wait().await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn a_store_with_an_older_schema_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("edge.db");
        let store = EdgeStore::open(&path).await.unwrap();
        let older = SCHEMA_VERSION - 1;
        sqlx::query(AssertSqlSafe(format!("PRAGMA user_version = {older}")))
            .execute(store.pool())
            .await
            .unwrap();
        let closed = store.closed();
        drop(store);
        closed.wait().await.unwrap();
        let error = EdgeStore::open(&path).await.unwrap_err().to_string();
        assert!(error.contains(&older.to_string()), "{error}");
    }

    #[tokio::test]
    async fn expired_ids_are_reusable_whether_or_not_the_call_finished() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("edge.db");
        let store = EdgeStore::open(&path).await.unwrap();
        let partition = "partition".parse().unwrap();
        let operation = "sample:device/write@1".parse().unwrap();
        let Claim::New(old) = store
            .claim(&partition, &operation, "released", &[1])
            .await
            .unwrap()
        else {
            panic!()
        };
        store.release(old).await.unwrap();
        for key in ["completed", "unfinished"] {
            let Claim::New(id) = store
                .claim(&partition, &operation, key, &[1])
                .await
                .unwrap()
            else {
                panic!()
            };
            if key == "completed" {
                assert!(store.complete(old, "late").await.is_err());
                assert!(store.release(old).await.is_err());
                store.complete(id, "done").await.unwrap();
            }
        }
        sqlx::query("UPDATE claim SET begun_at=0")
            .execute(store.pool())
            .await
            .unwrap();
        for key in ["completed", "unfinished"] {
            assert!(matches!(
                store
                    .claim(&partition, &operation, key, &[2])
                    .await
                    .unwrap(),
                Claim::New(_)
            ));
        }
        sqlx::query("UPDATE claim SET begun_at=0")
            .execute(store.pool())
            .await
            .unwrap();
        let closed = store.closed();
        drop(store);
        closed.wait().await.unwrap();
        let store = EdgeStore::open(&path).await.unwrap();
        let empty: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM claim)")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert!(empty);
    }
}
