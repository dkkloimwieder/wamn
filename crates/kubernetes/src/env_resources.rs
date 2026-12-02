//! Kubernetes operations used by the operator to provision orgs and envs.

use anyhow::Context as _;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use k8s_openapi::api::core::v1::Secret;
use kube::{
    Api,
    api::{Patch, PatchParams},
};
use serde_json::json;

use wamn_kubernetes_client::client::{KubernetesApi, REQUEST_TIMEOUT};

/// The chart creates the Secret. The SQL Job writes the login and password to it together.
pub async fn publish_login(
    api: &KubernetesApi,
    namespace: &str,
    name: &str,
    login: &str,
    password: &str,
) -> anyhow::Result<()> {
    let secrets = Api::<Secret>::namespaced(api.client(), namespace);
    let patch = json!({
        "data": {"username": STANDARD.encode(login), "password": STANDARD.encode(password)},
    });
    tokio::time::timeout(
        REQUEST_TIMEOUT,
        secrets.patch(name, &PatchParams::default(), &Patch::Merge(&patch)),
    )
    .await?
    .with_context(|| format!("publish database login to Secret {namespace}/{name}"))?;
    Ok(())
}
