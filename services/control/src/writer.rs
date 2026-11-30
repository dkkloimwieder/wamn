//! The serialized control writer and its reconnecting Pooler client.

use std::{fmt, time::Duration};

use sqlx::{Connection as _, PgConnection};
use tokio::{
    sync::{MappedMutexGuard, Mutex, MutexGuard},
    time::timeout,
};

const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

/// The client connection that serializes writes through the transaction Pooler.
pub(crate) struct Writer {
    database: String,
    connection: Mutex<Option<PgConnection>>,
}

impl fmt::Debug for Writer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Writer").finish_non_exhaustive()
    }
}

impl Writer {
    /// Keep the startup connection and the configuration used to open it.
    pub(crate) fn new(database: String, connection: PgConnection) -> Self {
        Self {
            database,
            connection: Mutex::new(Some(connection)),
        }
    }

    pub(crate) async fn lock(&self) -> anyhow::Result<MappedMutexGuard<'_, PgConnection>> {
        let mut guard = timeout(CONNECTION_TIMEOUT, self.connection.lock())
            .await
            .map_err(|source| ReconnectError {
                source: source.into(),
            })?;
        if let Some(mut connection) = guard.take()
            && matches!(
                timeout(CONNECTION_TIMEOUT, connection.ping()).await,
                Ok(Ok(()))
            )
        {
            return Ok(MutexGuard::map(guard, |stored| stored.insert(connection)));
        }

        // Hold the lock during the reconnect attempt so only one caller can open a writer.
        let connection = timeout(CONNECTION_TIMEOUT, wamn_postgres::connect(&self.database))
            .await
            .map_err(|source| ReconnectError {
                source: source.into(),
            })?
            .map_err(|source| ReconnectError { source })?;
        Ok(MutexGuard::map(guard, |stored| stored.insert(connection)))
    }
}

#[derive(Debug)]
struct ReconnectError {
    source: anyhow::Error,
}

impl fmt::Display for ReconnectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("reconnect control writer")
    }
}

impl std::error::Error for ReconnectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}
