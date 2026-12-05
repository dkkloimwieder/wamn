//! Platform NATS StatefulSet and pod queries.

use std::time::Duration;

use anyhow::Context as _;
use k8s_openapi::api::apps::v1::StatefulSet;
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use kube::api::ListParams;

pub const NATS_DEADLINE: Duration = Duration::from_secs(300);

pub async fn members(pods: &Api<Pod>, set: &StatefulSet) -> anyhow::Result<Vec<Pod>> {
    let uid = set.metadata.uid.as_deref().context("NATS StatefulSet UID")?;
    Ok(pods
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|pod| {
            pod.metadata
                .owner_references
                .iter()
                .flatten()
                .any(|owner| owner.uid == uid)
        })
        .collect())
}
