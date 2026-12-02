//! Native route delivery for each resolved application workload.

use std::sync::Arc;

use wamn_app::app_config::AppConfig;
use wamn_authentication::authorization::Authorization;
use wamn_plugin::OperationHost;

use super::host_route::HostRouteDelivery;

pub(super) struct Files {
    postgres: Arc<OperationHost>,
    authorization: Arc<Authorization>,
}

impl Files {
    pub(super) fn new(postgres: Arc<OperationHost>, authorization: Arc<Authorization>) -> Self {
        Self {
            postgres,
            authorization,
        }
    }

    pub(super) fn register(&self, workload: &str, app: Arc<AppConfig>) {
        self.postgres.register_file_routes(workload, app);
    }

    pub(super) fn unregister(&self, workload: &str) {
        self.postgres.unregister_file_routes(workload);
    }

    pub(super) async fn routes(&self, workload: &str) -> anyhow::Result<HostRouteDelivery> {
        Ok(HostRouteDelivery::new(
            self.postgres.file_routes(workload).await?,
            Arc::clone(&self.postgres),
            Arc::clone(&self.authorization),
        ))
    }
}
