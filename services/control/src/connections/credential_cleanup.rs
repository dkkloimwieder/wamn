//! Remove expired credential values from project Secrets.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use uuid::Uuid;
use wamn_connection::project_connections::store::CredentialReference;
use wamn_env::registry::deployment::instance_suffix;
use wamn_registry::{Triple, instance_suffix::InstanceSuffix};

use super::{
    credentials::{KubernetesStore, WriteCredentials},
    project::unpublished_credentials,
};

const UNPUBLISHED_MIN_AGE: Duration = Duration::from_secs(3600);

/// Collect expired Secret versions that have no credential row.
pub(crate) async fn collect_unpublished(
    store: &KubernetesStore,
    system: &sqlx::PgPool,
    connection: &mut sqlx::PgConnection,
    triple: &Triple,
    instance: &InstanceSuffix,
) -> anyhow::Result<()> {
    let reference =
        wamn_registry::credential_secret_name(&triple.org, &triple.project, &triple.env);
    let cutoff = SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .saturating_sub(UNPUBLISHED_MIN_AGE);
    let versions: Vec<_> = store
        .versions(&reference)
        .await?
        .into_iter()
        .filter_map(|version| Uuid::parse_str(&version).ok())
        .filter(|id| {
            id.get_version_num() == 7
                && id.get_timestamp().is_some_and(|timestamp| {
                    let (seconds, nanos) = timestamp.to_unix();
                    Duration::new(seconds, nanos) < cutoff
                })
        })
        .collect();
    if versions.is_empty() {
        return Ok(());
    }
    let unpublished = unpublished_credentials(connection, &versions).await?;
    if unpublished.is_empty() {
        return Ok(());
    }
    let active = instance_suffix(&mut *system.acquire().await?, triple).await?;
    if active.as_ref() != Some(instance) {
        return Ok(());
    }
    for id in unpublished {
        if let Err(error) = store.destroy(&reference, &id.to_string()).await {
            tracing::warn!(%error, "unpublished credential collection failed");
        }
    }
    Ok(())
}

/// Collect retired values without changing their immutable credential metadata.
pub(crate) async fn collect(store: &dyn WriteCredentials, credentials: Vec<CredentialReference>) {
    for credential in credentials {
        if let Err(error) = store
            .destroy(&credential.reference, &credential.version)
            .await
        {
            tracing::warn!(%error, "retired credential collection failed");
        }
    }
}
