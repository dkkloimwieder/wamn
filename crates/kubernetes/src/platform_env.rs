//! Wait for CloudNativePG to apply a Database.

use std::time::Duration;

use crate::Target;

/// Wait for CloudNativePG to apply the current generation of a named database.
///
/// # Errors
/// Names the Database if Kubernetes cannot read it or it stays unapplied.
pub async fn wait_database_applied(
    target: &Target,
    database: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    use wamn_kubernetes_client::client::{resource, wait_named};
    let databases = resource(
        target.client.client(),
        &target.namespace,
        "postgresql.cnpg.io",
        "v1",
        "Database",
        "databases",
    );
    wait_named(&databases, database, timeout, |object| {
        Ok(object
            .filter(|object| {
                object.data["status"]["applied"] == true
                    && object.metadata.generation.is_some_and(|generation| {
                        object.data["status"]["observedGeneration"].as_i64() == Some(generation)
                    })
            })
            .map(drop))
    })
    .await
}
