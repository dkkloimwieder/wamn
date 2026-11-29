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
mod operation_phase;
pub mod runtime;
pub mod sql;
pub mod stage;
pub mod worker;
pub mod write;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use wamn_kubernetes::Target;
use wamn_platform_install::{database_files::DatabaseFiles, release_chart::bundle::SelectedChart};

type ChartSelector = fn(&Path) -> anyhow::Result<Arc<SelectedChart>>;

/// The platform inputs of the lifecycle verbs.
#[derive(Debug)]
pub struct Platform {
    /// The system database endpoint for operations that pin an advisory lock.
    pub system_database_url: String,
    /// The system database endpoint for SQL that needs no session state.
    pub system_transaction_url: String,
    /// The operation worker's writer for database credentials.
    pub database_files: Arc<DatabaseFiles>,
    /// The cluster, its context and the operator release's namespace (R6).
    pub cluster: Arc<Target>,
    /// A stamped release chart directory.
    pub chart: PathBuf,
    /// Keep fetched chart files alive for this operation.
    pub chart_download: Option<Arc<SelectedChart>>,
    pub packages: Arc<wamn_release::deploy_packages::DeployPackages>,
    pub select_chart: ChartSelector,
    /// `<registry>/<repository>` for published and installed package artifacts.
    pub package_artifact_base: Option<String>,
    /// The identity issuer address for project user rows and NATS signing requests.
    pub identity_issuer: String,
    /// The shared in-cluster NATS endpoint.
    pub nats_url: String,
    /// Provider for the host's OAuth wrapping key.
    pub oauth_encryption: Option<wamn_envelope::encryption::Configuration>,
    /// The event broker for application capture and entity consumers.
    pub events: Option<wamn_event::deploy_broker::EventBroker>,
    pub broker: Arc<dyn wamn_event::deploy_broker::DeploymentBroker>,
}

impl Platform {
    /// Stage this database's credentials when running in an operation Job.
    pub async fn prepare_database(
        &self,
        config: &wamn_postgres::database::ConnectionConfig,
    ) -> anyhow::Result<()> {
        Box::pin(self.database_files.materialize(config)).await?;
        Ok(())
    }
}
