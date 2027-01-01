//! The serialized control writer and its reconnecting Pooler client.

use std::{
    fmt,
    ops::{Deref, DerefMut},
    sync::Arc,
    time::Duration,
};

use sqlx::{Connection as _, PgConnection};
use tokio::{
    sync::{Mutex, OwnedMutexGuard},
    time::timeout,
};

const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

/// The client connection that serializes writes through the transaction Pooler.
pub(crate) struct Writer {
    database: String,
    connection: Arc<Mutex<Option<PgConnection>>>,
}

type WriterLock = OwnedMutexGuard<Option<PgConnection>>;

pub(crate) struct WriterGuard(Option<(WriterLock, PgConnection)>);

impl Deref for WriterGuard {
    type Target = PgConnection;

    fn deref(&self) -> &Self::Target {
        &self.0.as_ref().expect("writer held until drop").1
    }
}

impl DerefMut for WriterGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0.as_mut().expect("writer held until drop").1
    }
}

impl Drop for WriterGuard {
    fn drop(&mut self) {
        let (mut guard, mut connection) = self.0.take().expect("writer held until drop");
        // A dropped transaction only queues ROLLBACK. Send it even if no request follows.
        tokio::spawn(async move {
            if responsive(&mut connection).await {
                *guard = Some(connection);
            }
        });
    }
}

async fn responsive(connection: &mut PgConnection) -> bool {
    matches!(
        timeout(CONNECTION_TIMEOUT, connection.ping()).await,
        Ok(Ok(()))
    )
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
            connection: Arc::new(Mutex::new(Some(connection))),
        }
    }

    pub(crate) async fn lock(&self) -> anyhow::Result<WriterGuard> {
        let mut guard = timeout(
            CONNECTION_TIMEOUT,
            Arc::clone(&self.connection).lock_owned(),
        )
        .await
        .map_err(|source| WriterError {
            message: "control writer is busy",
            source: source.into(),
        })?;
        if let Some(mut connection) = guard.take()
            && responsive(&mut connection).await
        {
            return Ok(WriterGuard(Some((guard, connection))));
        }

        // Hold the lock during the reconnect attempt so only one caller can open a writer.
        let connection = wamn_postgres::connect(&self.database)
            .await
            .map_err(|source| WriterError {
                message: "reconnect control writer",
                source,
            })?;
        Ok(WriterGuard(Some((guard, connection))))
    }
}

#[derive(Debug)]
struct WriterError {
    message: &'static str,
    source: anyhow::Error,
}

impl fmt::Display for WriterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message)
    }
}

impl std::error::Error for WriterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn dropped_transaction_releases_org_lock_while_writer_is_idle() -> anyhow::Result<()> {
    use crate::control_sql::lock_org_authority;

    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let database = postgres.admin_url();
    let writer = Writer::new(database.into(), wamn_postgres::connect(database).await?);
    let mut other = wamn_postgres::connect(database).await?;
    let org = "acme".parse()?;
    {
        let mut guard = writer.lock().await?;
        let mut transaction = guard.begin().await?;
        lock_org_authority(&mut transaction, &org).await?;
    }
    let mut transaction = other.begin().await?;
    timeout(
        Duration::from_secs(2),
        lock_org_authority(&mut transaction, &org),
    )
    .await??;
    transaction.commit().await?;
    Ok(())
}
