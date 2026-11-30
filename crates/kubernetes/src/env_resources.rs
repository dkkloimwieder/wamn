//! Kubernetes operations used by the operator to provision orgs and envs.

use anyhow::Context as _;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use k8s_openapi::api::core::v1::Secret;
use kube::{
    Api,
    api::{Patch, PatchParams, PostParams},
};
use serde::Deserialize as _;
use serde_json::{Value, json};

use crate::Target;
use wamn_kubernetes_client::client::{KubernetesApi, REQUEST_TIMEOUT, status_matches};

/// Publish both keys together to the Secret the operator prepared for the Job.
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

/// Prepare a basic-auth Secret for a database provisioning Job.
pub fn login_secret(namespace: &str, name: &str) -> Value {
    // A basic-auth Secret requires at least one login field.
    json!({
        "apiVersion": "v1", "kind": "Secret", "type": "kubernetes.io/basic-auth",
        "metadata": {"name": name, "namespace": namespace},
        "data": {"username": STANDARD.encode("pending")},
    })
}

/// Create a Secret once, preserving all data if it already exists.
pub async fn create_secret(target: &Target, object: &Value) -> anyhow::Result<()> {
    let secret = Secret::deserialize(object)?;
    let namespace = secret
        .metadata
        .namespace
        .as_deref()
        .context("Secret has no namespace")?;
    let name = secret
        .metadata
        .name
        .as_deref()
        .context("Secret has no name")?;
    let secrets = Api::<Secret>::namespaced(target.client.client(), namespace);
    let params = PostParams::default();
    match tokio::time::timeout(REQUEST_TIMEOUT, secrets.create(&params, &secret)).await? {
        Ok(_) => Ok(()),
        Err(error) if status_matches(&error, 409, "AlreadyExists") => Ok(()),
        Err(error) => Err(error).with_context(|| format!("create Secret {namespace}/{name}")),
    }
}

/// Create an OAuth Secret once and preserve its existing key on a retry.
pub async fn ensure_oauth_key(
    target: &Target,
    namespace: &str,
    name: &str,
    key: &[u8; 32],
) -> anyhow::Result<()> {
    create_secret(
        target,
        &json!({
            "apiVersion":"v1", "kind":"Secret", "type":"Opaque",
            "metadata":{"name":name,"namespace":namespace},
            "data":{"key":STANDARD.encode(key)},
        }),
    )
    .await
}
