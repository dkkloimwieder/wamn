//! Authorized connection reads and storage for OAuth tokens.

mod event;
mod oauth;
pub mod store;

use std::collections::BTreeMap;

use crate::connection_facts::ConnectionSource;
use crate::connection_memory::ConnectionFact;
use crate::oauth_token::{Available, Error, Fetch, Refresh};
use anyhow::Context as _;
use sqlx::{Connection as _, Postgres, Transaction};
use uuid::Uuid;
use wamn_envelope::encryption::Envelope;
use wamn_registry::ProjectId;

use wamn_postgres::{ConnectionGuard, ExecutorOpenError, WamnPostgres, open_executor_read};

use self::store::{ConnectionGeneration, ConnectionStore};

pub use event::{ConnectionEvent, EventOutcome, EventType};
pub use oauth::{
    OAUTH_LEASE_POLL_INTERVAL, OAuthLease, lock_active_generation, oauth_token_context,
};

struct ProjectDatabase<'a> {
    pools: &'a WamnPostgres,
    project: &'a ProjectId,
}

impl ProjectDatabase<'_> {
    async fn read<T>(
        &self,
        context: &'static str,
        read: impl AsyncFnOnce(&mut ConnectionStore<'_>) -> Result<T, sqlx::Error>,
    ) -> anyhow::Result<T> {
        let mut guard = Box::pin(open_executor_read(self.pools, self.project))
            .await
            .map_err(ExecutorOpenError::into_read_error)?;
        let value = read(&mut ConnectionStore::new(guard.connection()))
            .await
            .context(context)?;
        guard.commit().await?;
        Ok(value)
    }

    async fn oauth_transaction<T>(
        &self,
        operation: impl AsyncFnOnce(&mut Transaction<'_, Postgres>) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut guard = self.platform_connection().await?;
        let mut tx = guard.connection().begin().await?;
        let result = operation(&mut tx).await?;
        tx.commit().await?;
        guard.repool();
        Ok(result)
    }

    async fn platform_connection(&self) -> anyhow::Result<ConnectionGuard> {
        let (connection, _) = self.pools.checkout_platform(self.project).await?;
        Ok(ConnectionGuard::new(connection))
    }
}

pub(crate) async fn edge_connection(
    pools: &WamnPostgres,
    project: &ProjectId,
    name: &str,
    app: &str,
) -> anyhow::Result<Option<crate::connection_facts::EdgeConnection>> {
    ProjectDatabase { pools, project }
        .read("read device permission", async |store| {
            store.edge_connection(name, app).await
        })
        .await
}

pub(crate) async fn connection_fact(
    pools: &WamnPostgres,
    project: &ProjectId,
    id: &Uuid,
) -> anyhow::Result<Option<ConnectionFact>> {
    ProjectDatabase { pools, project }
        .read("read connection fact", async |store| store.fact(id).await)
        .await
}

pub(crate) async fn connection_generation(
    pools: &WamnPostgres,
    project: &ProjectId,
    id: &Uuid,
    generation: i64,
) -> anyhow::Result<Option<ConnectionGeneration>> {
    ProjectDatabase { pools, project }
        .read("read connection generation", async |store| {
            store.generation(id, generation).await
        })
        .await
}

pub(crate) async fn encrypted_credential(
    pools: &WamnPostgres,
    project: &ProjectId,
    id: Uuid,
    source: &mut ConnectionSource<'_>,
) -> anyhow::Result<Option<wamn_envelope::encryption::Encrypted>> {
    if let ConnectionSource::Session(connection) = source {
        return crate::connection_credentials::read_encrypted_credential(connection, id)
            .await
            .context("read encrypted credential");
    }
    let mut guard = ProjectDatabase { pools, project }
        .platform_connection()
        .await?;
    let value = crate::connection_credentials::read_encrypted_credential(guard.connection(), id)
        .await
        .context("read encrypted credential")?;
    guard.repool();
    Ok(value)
}

pub(crate) async fn env_connections(
    pools: &WamnPostgres,
    project: &ProjectId,
) -> anyhow::Result<BTreeMap<String, Uuid>> {
    ProjectDatabase { pools, project }
        .read("read environment connections", async |store| {
            store.env().await
        })
        .await
}

pub(crate) async fn oauth_token(
    pools: &WamnPostgres,
    project: &ProjectId,
    request: Refresh<'_>,
    envelope: &Envelope,
    fetch: Fetch<'_>,
) -> anyhow::Result<Result<Available, Error>> {
    oauth::get_token(
        &ProjectDatabase { pools, project },
        &request,
        envelope,
        fetch,
    )
    .await
}
