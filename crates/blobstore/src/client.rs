//! Open object storage under an active connection generation.

use std::sync::Arc;

use anyhow::Context as _;
use url::Url;
use wamn_app::MAX_HOST_CALL_DURATION;
use wamn_connection::connection_facts::{
    ConnectionAnswer, ConnectionDefinition, ConnectionFacts, ConnectionSource,
};
use wamn_connection::invocation::ReleaseContext;
use wamn_connection_type::google::GcsLogin;
use wamn_connection_type::{
    BlobstoreDefinition, BlobstoreProvider, ConnectionDefinitionError, RuntimeType,
};
use wamn_storage::client::{self, StoreClient};

use crate::files::{FileStorageError, FileStorageErrorType, StoredFiles};
use crate::store::{BoundContainer, ConnectionAuthority, ContainerObjects};

/// Shares clients by connection identity and active generation.
pub struct ObjectStorage {
    stores: moka::sync::Cache<(uuid::Uuid, i64), Arc<StoreClient>>,
    store_origin: Option<Url>,
}

impl std::fmt::Debug for ObjectStorage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ObjectStorage")
            .finish_non_exhaustive()
    }
}

impl Default for ObjectStorage {
    fn default() -> Self {
        Self::new(None)
    }
}

impl ObjectStorage {
    /// Share storage clients that can reach the optional platform object store origin.
    pub fn new(store_origin: Option<Url>) -> Self {
        Self {
            stores: wamn_connection::connection_memory::bounded(),
            store_origin,
        }
    }

    /// Open a confined container for a declared guest binding.
    pub async fn container(
        &self,
        facts: &Arc<ConnectionFacts>,
        id: uuid::Uuid,
        read_only: bool,
    ) -> anyhow::Result<Arc<BoundContainer>> {
        let mut source = ConnectionSource::Pool;
        let answer = active_answer(facts, &id, &mut source)
            .await?
            .context("connection disabled")?;
        anyhow::ensure!(
            facts.runtime_type(&id) == Some(RuntimeType::Host),
            "not a native store"
        );
        let (container, _, _) = self
            .bind(facts, id, read_only, &answer, &mut source)
            .await?;
        Ok(Arc::new(container))
    }

    /// Open file storage after the native host authorizes its package binding.
    pub async fn open_files(
        &self,
        context: &ReleaseContext,
        id: uuid::Uuid,
        read_only: bool,
        deadline: tokio::time::Instant,
        source: &mut ConnectionSource<'_>,
    ) -> Result<StoredFiles, FileStorageError> {
        let open = async {
            let release = &context.release;
            let facts = &context.connections;
            anyhow::ensure!(
                facts.project_env_key()
                    == &wamn_registry::name::project_env_key(
                        &release.org,
                        &release.project,
                        &release.env
                    ),
                "file connection target mismatch"
            );
            let answer = active_answer(facts, &id, source)
                .await?
                .context("file connection disabled")?;
            let (container, client, bound) =
                self.bind(facts, id, read_only, &answer, source).await?;
            Ok::<_, anyhow::Error>(StoredFiles::new(
                container,
                client.signer.clone(),
                bound.cdn_host.clone(),
                &release.env,
                deadline,
            ))
        };
        let open = tokio::time::timeout(
            deadline.saturating_duration_since(tokio::time::Instant::now()),
            open,
        )
        .await
        .map_err(|error| FileStorageError::new(FileStorageErrorType::Deadline, "open", error))?;
        open.map_err(|error| {
            FileStorageError::new(
                FileStorageErrorType::Refused,
                "open",
                error.into_boxed_dyn_error(),
            )
        })
    }

    async fn bind<'a>(
        &self,
        facts: &Arc<ConnectionFacts>,
        id: uuid::Uuid,
        read_only: bool,
        answer: &'a ConnectionAnswer,
        source: &mut ConnectionSource<'_>,
    ) -> anyhow::Result<(BoundContainer, Arc<StoreClient>, &'a BlobstoreDefinition)> {
        let ConnectionDefinition::Blobstore(bound) = &answer.definition else {
            return Err(ConnectionDefinitionError::not_storage_integration().into());
        };
        let bound = bound
            .as_ref()
            .map_err(|error| anyhow::Error::new(Arc::clone(error)))?;
        let client = self.client(facts, id, answer, bound, source).await?;
        let container = BoundContainer {
            objects: ContainerObjects::new(
                client.store.clone(),
                Arc::clone(&bound.container),
                Arc::clone(&bound.prefix),
                read_only,
            ),
            authority: ConnectionAuthority {
                facts: Arc::clone(facts),
                id,
                generation: answer.fact.active_generation,
            },
        };
        Ok((container, client, bound))
    }

    async fn client(
        &self,
        facts: &ConnectionFacts,
        id: uuid::Uuid,
        answer: &ConnectionAnswer,
        bound: &BlobstoreDefinition,
        source: &mut ConnectionSource<'_>,
    ) -> anyhow::Result<Arc<StoreClient>> {
        let key = (id, answer.fact.active_generation);
        if let Some(client) = self.stores.get(&key) {
            return Ok(client);
        }
        let mut read_secret = async |id| facts.secret_from(id, None, source).await;
        let credential_id = answer.fact.credential_id;
        let client = match &bound.provider {
            BlobstoreProvider::S3(s3) => {
                let secret =
                    read_secret(credential_id.context("storage credential unavailable")?).await?;
                self.stores.try_get_with(key, || {
                    client::s3(
                        s3,
                        &bound.container,
                        secret.expose(),
                        MAX_HOST_CALL_DURATION,
                        wamn_http::object_store_address_rule(
                            &s3.endpoint,
                            self.store_origin.as_ref(),
                        ),
                    )
                    .map(Arc::new)
                })
            }
            BlobstoreProvider::Gcs => {
                let login = GcsLogin::parse(&answer.generation.auth_type, credential_id)
                    .map_err(anyhow::Error::msg)?;
                let secret;
                let login = match login {
                    GcsLogin::Host => GcsLogin::Host,
                    GcsLogin::Client(id) => {
                        secret = read_secret(id).await?;
                        GcsLogin::Client(secret.expose())
                    }
                };
                self.stores.try_get_with(key, || {
                    client::gcs_with_login(&bound.container, MAX_HOST_CALL_DURATION, login)
                        .map(Arc::new)
                })
            }
        };
        client.map_err(|error| anyhow::anyhow!("storage client construction failed: {error}"))
    }
}

/// The fact of connection `id` while it is active.
async fn active_answer(
    facts: &ConnectionFacts,
    id: &uuid::Uuid,
    source: &mut ConnectionSource<'_>,
) -> anyhow::Result<Option<Arc<ConnectionAnswer>>> {
    Ok(facts
        .answer_from(id, source)
        .await?
        .filter(|answer| crate::observation::authorized(Some(answer), None)))
}
