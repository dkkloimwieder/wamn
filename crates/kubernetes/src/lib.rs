//! Kubernetes deployment resources, Helm releases, and Job execution.

pub mod deployment_components;
pub mod env_resources;
pub mod helm;
pub mod job;
pub mod org_resources;
pub mod platform_env;
pub mod web_release;
pub mod worker_mounts;

use std::path::PathBuf;

use anyhow::Context as _;
use kube::{
    Config,
    config::{KubeConfigOptions, Kubeconfig},
};
use wamn_kubernetes_client::{Error, client::KubernetesApi};

/// A selected cluster and namespace for command line operations.
#[derive(Clone, Debug)]
pub struct Target {
    pub kubeconfig: PathBuf,
    pub context: String,
    pub namespace: String,
    pub client: KubernetesApi,
}

impl Target {
    pub fn in_cluster(
        kubeconfig: PathBuf,
        context: &str,
        namespace: String,
    ) -> Result<Self, Error> {
        Ok(Self {
            kubeconfig,
            context: context.to_owned(),
            namespace,
            client: KubernetesApi::in_cluster_with_body_limit(usize::MAX)?,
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
