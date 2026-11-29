//! Locks for environment lifecycle operations.

use anyhow::{Context as _, bail};
use sqlx::PgConnection as Client;
use sqlx::{Connection as _, Row as _};
use std::{sync::Arc, time::Duration};
use tokio::task::JoinHandle;

use wamn_postgres::{ENV_LOCK_SQL, connect};
use wamn_registry::{EnvName, OrgId, Triple};

use crate::env::database::DatabaseConnection;
use crate::env_sql_effects::{connect_for_delete, connect_project};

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
    pub(crate) async fn open(
        connection: DatabaseConnection<'_>,
        org: &OrgId,
        env: &EnvName,
    ) -> anyhow::Result<Self> {
        match connection {
            DatabaseConnection::Direct(input) => {
                Self::acquire_env(connect(input).await?, org, env).await
            }
            DatabaseConnection::EnvPhase(input) => {
                Ok(Self::under_companion_lock(connect(input).await?))
            }
            DatabaseConnection::Wait { input, database } => {
                let client =
                    crate::platform_database::wait_project_connection(input, database).await?;
                Self::acquire_env(client, org, env).await
            }
            DatabaseConnection::Delete { input, data } => {
                let client = connect_for_delete(connect_project(input), data).await?;
                Self::acquire_env(client, org, env).await
            }
        }
    }

    pub(crate) async fn hold<T>(
        connection: DatabaseConnection<'_>,
        triple: &Triple,
        operation: impl AsyncFnOnce(&Self) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let lock = Self::open(connection, &triple.org, &triple.env).await?;
        let result = lock.protect(operation(&lock)).await;
        lock.release().await;
        result
    }

    pub(crate) fn protect<T>(
        &self,
        operation: impl Future<Output = anyhow::Result<T>>,
    ) -> impl Future<Output = anyhow::Result<T>> {
        // Keep the guarded SQL futures out of the worker's stack frame.
        let operation = Box::pin(operation);
        async move {
            let Some(mut lost) = self.guard.as_ref().map(|guard| guard.lost.clone()) else {
                return operation.await;
            };
            tokio::select! {
                biased;
                _ = lost.wait_for(|lost| *lost) => anyhow::bail!("lifecycle lock lost; operation stopped"),
                result = operation => result,
            }
        }
    }

    /// Take exclusive ownership of the host shared by an org and environment.
    async fn acquire_env(client: Client, org: &OrgId, env: &EnvName) -> anyhow::Result<Self> {
        let lock = Self::start(client).await?;
        if !lock
            .try_acquire(ENV_LOCK_SQL, &[org.as_str(), env.as_str()])
            .await?
        {
            bail!("{DEPLOYMENT_IN_PROGRESS}: environment {org}/{env}");
        }
        Ok(lock)
    }

    /// Use transaction pooling when the companion Job already owns the lock.
    fn under_companion_lock(client: Client) -> Self {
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

    /// Borrow the connection for SQL. A lock heartbeat waits for this guard.
    /// End any transaction before waiting on external work.
    pub async fn client(&self) -> tokio::sync::MutexGuard<'_, Client> {
        self.client.lock().await
    }
}
