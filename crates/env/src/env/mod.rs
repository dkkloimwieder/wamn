//! Independent environment provisioning, initialization, and targeted application activation.

pub mod analyse;
pub mod bindings;
mod broker;
pub mod capture_gap;
pub mod chart_values;
pub mod database;
mod delete;
pub mod document;
pub mod drain;
pub mod ensure;
pub mod lifecycle;
pub mod operation;
mod refresh;
mod release;
mod restore;
pub mod runtime;
pub mod sql;
pub mod stage;
pub mod worker;
pub mod write;

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;
use wamn_kubernetes::Target;
use wamn_platform_install::org::WorkloadNetwork;
use wamn_platform_install::release_chart::{PodRegistry, bundle::SelectedChart};

use crate::database_files::DatabaseFiles;

/// The platform inputs of the lifecycle verbs.
#[derive(Debug)]
pub struct Platform {
    /// The system database endpoint for operations that pin an advisory lock.
    pub system_database_url: String,
    /// The system database endpoint for SQL that needs no session state.
    pub system_transaction_url: String,
    /// The operation worker's writer for database credentials.
    pub database_files: DatabaseFiles,
    /// The cluster, its context and the operator release's namespace (R6).
    pub cluster: Arc<Target>,
    /// The local path or OCI reference used to select the release chart.
    pub chart_reference: PathBuf,
    /// The selected chart and its temporary files for this operation.
    pub selected_chart: Option<SelectedChart>,
    /// The registry address that pods use on kind.
    pub pod_registry: Option<PodRegistry>,
    pub packages: Arc<wamn_release::deploy_packages::DeployPackages>,
    /// `<registry>/<repository>` for published and installed package artifacts.
    pub package_artifact_base: Option<String>,
    /// The identity issuer address for project user rows and NATS signing requests.
    pub identity_issuer: String,
    /// The shared in-cluster NATS endpoint.
    pub nats_url: String,
    /// The replica count of the source and topic streams from the platform chart.
    pub nats_members: NonZeroU32,
    /// Network settings from the platform chart.
    pub workload_network: WorkloadNetwork,
    /// Whether project databases and environment hosts run on the nodes of their role.
    pub node_roles: bool,
    /// Core instances that each host pod admits at once. None keeps the host default.
    pub host_core_instances: Option<NonZeroU32>,
    /// WAL thresholds and sampling interval for each host.
    pub host_capture_throttle: Option<serde_json::Value>,
    /// Origin and egress destinations for the platform object store, if configured.
    pub object_store: Option<serde_json::Value>,
    /// Settings passed to the host chart.
    pub host_tracing: wamn_platform_install::org::TraceSettings,
    /// Provider for the host's OAuth wrapping key.
    pub oauth_encryption: Option<wamn_envelope::encryption::Configuration>,
}

impl Platform {
    fn chart_directory(&self) -> anyhow::Result<&Path> {
        self.selected_chart
            .as_ref()
            .map(SelectedChart::directory)
            .context("release chart is not selected")
    }

    /// Stage this database's credentials when running in an operation Job.
    pub async fn prepare_database(
        &self,
        config: &wamn_postgres::database::ConnectionConfig,
    ) -> anyhow::Result<()> {
        Box::pin(self.database_files.materialize(config)).await?;
        Ok(())
    }
}
