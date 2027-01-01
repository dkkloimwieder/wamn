//! Kubernetes operations used by the operator to provision orgs and envs.

use anyhow::Context as _;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use k8s_openapi::api::core::v1::Secret;
use kube::{
    Api,
    api::{Patch, PatchParams},
};
use serde_json::json;

use wamn_kubernetes_client::client::{KubernetesApi, REQUEST_TIMEOUT, status_matches};

/// Set or remove the worker password at the given version and return the resulting version.
pub async fn patch_login_password(
    api: &KubernetesApi,
    name: &str,
    resource_version: &str,
    password: Option<&str>,
) -> anyhow::Result<String> {
    let namespace = &api.namespace;
    let secrets = Api::<Secret>::namespaced(api.client(), namespace);
    let patch = json!({
        "metadata": {"resourceVersion": resource_version},
        "data": {"password": password.map(|value| STANDARD.encode(value))},
    });
    let metadata = tokio::time::timeout(
        REQUEST_TIMEOUT,
        secrets.patch_metadata(name, &PatchParams::default(), &Patch::Merge(&patch)),
    )
    .await?
    .map_err(|error| {
        let message = if status_matches(&error, 409, "Conflict") {
            format!("Secret {namespace}/{name} changed before the password patch")
        } else {
            format!("patch the password in Secret {namespace}/{name}")
        };
        anyhow::Error::new(error).context(message)
    })?;
    metadata
        .metadata
        .resource_version
        .filter(|version| !version.is_empty())
        .with_context(|| format!("Secret {namespace}/{name} patch returned no resource version"))
}

const CONTROL_VERIFIER: &str = "wamn.dev/control-verifier-sha256";

/// Read only the chart-created Secret's metadata with the SQL Job's patch access.
pub async fn control_verifier_digest(
    api: &KubernetesApi,
    namespace: &str,
    name: &str,
) -> anyhow::Result<Option<String>> {
    let secrets = Api::<Secret>::namespaced(api.client(), namespace);
    let metadata = tokio::time::timeout(
        REQUEST_TIMEOUT,
        secrets.patch_metadata(name, &PatchParams::default(), &Patch::Merge(json!({}))),
    )
    .await?
    .with_context(|| format!("read metadata of Secret {namespace}/{name}"))?;
    Ok(metadata
        .metadata
        .annotations
        .and_then(|mut annotations| annotations.remove(CONTROL_VERIFIER)))
}

/// Publish the control login and the digest of its stored verifier together.
pub async fn publish_login(
    api: &KubernetesApi,
    namespace: &str,
    name: &str,
    login: &str,
    password: &str,
    verifier_digest: &str,
) -> anyhow::Result<()> {
    let secrets = Api::<Secret>::namespaced(api.client(), namespace);
    let patch = json!({
        "metadata": {"annotations": {(CONTROL_VERIFIER): verifier_digest}},
        "data": {"username": STANDARD.encode(login), "password": STANDARD.encode(password)},
    });
    tokio::time::timeout(
        REQUEST_TIMEOUT,
        secrets.patch_metadata(name, &PatchParams::default(), &Patch::Merge(&patch)),
    )
    .await?
    .with_context(|| format!("publish database login to Secret {namespace}/{name}"))?;
    Ok(())
}
