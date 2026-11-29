//! Connection credential versions managed by control.

use uuid::Uuid;
use wamn_connection::administration::ConnectionError;
use wamn_kubernetes_client::kubernetes::{CredentialSecret, CredentialSecrets};

use super::administration::store_error;

/// Save and retire credential values without exposing the storage client.
#[async_trait::async_trait]
pub(crate) trait WriteCredentials: Send + Sync {
    /// Save a new immutable version under the project's Secret name.
    async fn put(
        &self,
        target: CredentialSecret<'_>,
        id: Uuid,
        value: &[u8],
    ) -> anyhow::Result<StoreVersion>;

    /// Remove an immutable version, including when it is already absent.
    async fn destroy(&self, reference: &str, version: &str) -> anyhow::Result<()>;
}

/// Read, save, and retire control-plane credential versions.
#[derive(Debug)]
pub(crate) struct KubernetesStore<'a> {
    namespace: &'a str,
}

impl<'a> KubernetesStore<'a> {
    /// Use a namespace already resolved from the project environment.
    pub(crate) fn in_namespace(namespace: &'a str) -> Self {
        Self { namespace }
    }

    fn credentials(&self) -> Result<CredentialSecrets, wamn_kubernetes_client::Error> {
        CredentialSecrets::in_namespace(self.namespace)
    }

    pub(crate) async fn read(&self, reference: &str, version: &str) -> anyhow::Result<Vec<u8>> {
        let store = self.credentials()?;
        Ok(store.get(reference, version).await?)
    }
}

#[async_trait::async_trait]
impl WriteCredentials for KubernetesStore<'_> {
    async fn put(
        &self,
        target: CredentialSecret<'_>,
        id: Uuid,
        value: &[u8],
    ) -> anyhow::Result<StoreVersion> {
        let version = self.credentials()?.put(&target, id, value).await?;
        Ok(StoreVersion {
            reference: target.name,
            version,
        })
    }

    async fn destroy(&self, reference: &str, version: &str) -> anyhow::Result<()> {
        Ok(self.credentials()?.destroy(reference, version).await?)
    }
}

/// Destroy the stored credential versions after the inactive state commits.
pub(crate) async fn destroy_credentials(
    store: &dyn WriteCredentials,
    credentials: &serde_json::Value,
) -> Result<(), ConnectionError> {
    for credential in credentials.as_array().into_iter().flatten() {
        store
            .destroy(
                credential["ref"].as_str().expect("database reference"),
                credential["version"].as_str().expect("database version"),
            )
            .await
            .map_err(store_error)?;
    }
    Ok(())
}

/// The immutable database reference returned by a credential write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoreVersion {
    pub(crate) reference: String,
    pub(crate) version: String,
}
