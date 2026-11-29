//! Locks for environment lifecycle operations.

use anyhow::{Context as _, bail};
use sqlx::PgConnection as Client;
use sqlx::{Connection as _, Row as _};
use std::{sync::Arc, time::Duration};
use tokio::task::JoinHandle;

use wamn_postgres::ENV_LOCK_SQL;
use wamn_registry::{EnvName, OrgId, Triple};

/// The refusal when another operation holds the lock.
pub const DEPLOYMENT_IN_PROGRESS: &str = "deployment in progress";

/// A database connection for a lifecycle operation. A held lock uses a
/// one-second heartbeat so PostgreSQL does not expire its idle session.
pub struct LifecycleLock {
    client: Arc<tokio::sync::Mutex<Client>>,
    guard: Option<LockGuard>,
}

struct LockGuard {
    heartbeat: JoinHandle<()>,
    lost: tokio::sync::watch::Receiver<bool>,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        self.heartbeat.abort();
    }
}

impl std::fmt::Debug for LifecycleLock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LifecycleLock")
            .finish_non_exhaustive()
    }
}

impl LifecycleLock {
    /// Take exclusive ownership of the host shared by an org and environment.
    pub async fn acquire_env(client: Client, org: &OrgId, env: &EnvName) -> anyhow::Result<Self> {
        let lock = Self::start(client).await?;
        if !lock
            .try_acquire(ENV_LOCK_SQL, &[org.as_str(), env.as_str()])
            .await?
        {
            bail!("{DEPLOYMENT_IN_PROGRESS}: environment {org}/{env}");
        }
        Ok(lock)
    }

    /// Wait for active deployments before taking exclusive environment ownership.
    pub async fn acquire_wait(client: Client, triple: &Triple) -> anyhow::Result<Self> {
        let lock = Self::start(client).await?;
        while !lock
            .try_acquire(ENV_LOCK_SQL, &[triple.org.as_str(), triple.env.as_str()])
            .await?
        {}
        Ok(lock)
    }

    /// Use transaction pooling when the companion Job already owns the lock.
    pub(crate) fn under_companion_lock(client: Client) -> Self {
        Self {
            client: Arc::new(tokio::sync::Mutex::new(client)),
            guard: None,
        }
    }

    async fn start(mut client: Client) -> anyhow::Result<Self> {
        sqlx::raw_sql("SET idle_session_timeout = '5s'")
            .execute(&mut client)
            .await?;
        let client = Arc::new(tokio::sync::Mutex::new(client));
        let heartbeat = Arc::clone(&client);
        let (sender, lost) = tokio::sync::watch::channel(false);
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let mut client = heartbeat.lock().await;
                if !matches!(
                    tokio::time::timeout(Duration::from_secs(3), client.ping()).await,
                    Ok(Ok(()))
                ) {
                    sender.send_replace(true);
                    return;
                }
            }
        });
        Ok(Self {
            client,
            guard: Some(LockGuard { heartbeat, lost }),
        })
    }

    async fn try_acquire(&self, sql: &str, params: &[&str]) -> anyhow::Result<bool> {
        // Allow a dead holder's five-second idle timeout to expire before refusing.
        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                let mut client = self.client.lock().await;
                let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()));
                for value in params {
                    query = query.bind(value);
                }
                if query.fetch_one(&mut *client).await?.get::<bool, _>(0) {
                    return Ok::<_, sqlx::Error>(true);
                }
                drop(client);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap_or(Ok(false))
        .context("take the lifecycle lock")
    }

    /// Release the lock before the verb returns, without waiting for session expiry.
    pub async fn release(self) {
        let Some(guard) = &self.guard else {
            return;
        };
        guard.heartbeat.abort();
        if *guard.lost.borrow() {
            return;
        }
        let _ = sqlx::query("SELECT pg_advisory_unlock_all()")
            .execute(&mut *self.client.lock().await)
            .await
            .map(|result| result.rows_affected());
    }

    /// Subscribe to loss of the session holding the advisory locks.
    pub(crate) fn loss_signal(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        self.guard.as_ref().map(|guard| guard.lost.clone())
    }

    /// Borrow the connection for SQL. A lock heartbeat waits for this guard.
    /// End any transaction before waiting on external work.
    pub async fn client(&self) -> tokio::sync::MutexGuard<'_, Client> {
        self.client.lock().await
    }
}
