//! Kubernetes deployment resources, Helm releases, and Job execution.

pub mod capture_state;
pub mod deployment_components;
pub mod env_resources;
pub mod helm;
pub mod job;
pub mod org_resources;
pub mod platform_env;
pub mod web_release;
pub mod worker_mounts;

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use kube::{
    Config,
    config::{KubeConfigOptions, Kubeconfig},
};
use serde_json::json;
use wamn_kubernetes_client::{Error, client::KubernetesApi, failure};

/// A selected cluster and namespace for command line operations.
#[derive(Clone, Debug)]
pub struct Target {
    pub kubeconfig: PathBuf,
    pub context: String,
    pub namespace: String,
    pub client: KubernetesApi,
}

impl Target {
    /// Use the mounted service account and write the Helm configuration.
    ///
    /// # Errors
    /// Returns an error if the client or its Helm configuration cannot be set up.
    pub fn in_cluster(namespace: &str) -> Result<Self, Error> {
        let kubeconfig = PathBuf::from("/work/kubeconfig");
        let context = "operation";
        let client = KubernetesApi::in_cluster_with_body_limit(usize::MAX)?;
        write_kubeconfig(&kubeconfig, context, namespace)?;
        Ok(Self {
            kubeconfig,
            context: context.to_owned(),
            namespace: namespace.to_owned(),
            client,
        })
    }

    pub async fn developer(namespace: &str) -> anyhow::Result<Self> {
        let kubeconfig = Kubeconfig::read().context("read kubeconfig")?;
        let context = kubeconfig
            .current_context
            .as_deref()
            .filter(|value| !value.is_empty())
            .context("kubeconfig has no current context")?
            .to_owned();
        let config = Config::from_custom_kubeconfig(
            kubeconfig,
            &KubeConfigOptions {
                context: Some(context.clone()),
                ..KubeConfigOptions::default()
            },
        )
        .await
        .with_context(|| format!("load Kubernetes context {context}"))?;
        Ok(Self {
            kubeconfig: PathBuf::new(),
            context,
            namespace: namespace.to_owned(),
            client: KubernetesApi::from_config_with_body_limit(config, usize::MAX)?,
        })
    }
}

fn write_kubeconfig(path: &Path, context: &str, namespace: &str) -> Result<(), Error> {
    let host = std::env::var("KUBERNETES_SERVICE_HOST")
        .map_err(|source| failure("read service host", namespace, source))?;
    let port = std::env::var("KUBERNETES_SERVICE_PORT").unwrap_or_else(|_| "443".into());
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    let account = "/var/run/secrets/kubernetes.io/serviceaccount";
    let value = json!({"apiVersion":"v1","kind":"Config","current-context":context,
        "clusters":[{"name":"cluster","cluster":{"server":format!("https://{host}:{port}"),"certificate-authority":format!("{account}/ca.crt")}}],
        "users":[{"name":"worker","user":{"tokenFile":format!("{account}/token")}}],
        "contexts":[{"name":context,"context":{"cluster":"cluster","user":"worker","namespace":namespace}}]});
    let contents = serde_json::to_vec(&value)
        .map_err(|source| failure("encode kubeconfig", &path.to_string_lossy(), source))?;
    std::fs::write(path, contents)
        .map_err(|source| failure("write kubeconfig", &path.to_string_lossy(), source))
}
