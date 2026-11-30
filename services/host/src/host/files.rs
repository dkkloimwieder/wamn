//! Native route delivery for each resolved application workload.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use anyhow::Context as _;
use wamn_app::app_config::AppConfig;
use wamn_authentication::authorization::Authorization;
use wamn_plugin::OperationHost;

use super::host_route::HostRouteDelivery;

type AppFiles = tokio::sync::OnceCell<Arc<HostRouteDelivery>>;

pub(super) struct Files {
    postgres: Arc<OperationHost>,
    authorization: Arc<Authorization>,
    apps: RwLock<HashMap<String, Arc<AppFiles>>>,
}

impl Files {
    pub(super) fn new(postgres: Arc<OperationHost>, authorization: Arc<Authorization>) -> Self {
        Self {
            postgres,
            authorization,
            apps: RwLock::default(),
        }
    }

    pub(super) fn register(&self, workload: &str, app: Arc<AppConfig>) {
        let mut apps = self
            .apps
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.postgres.register_file_routes(workload, app);
        apps.insert(workload.to_owned(), Arc::new(AppFiles::new()));
    }

    pub(super) fn unregister(&self, workload: &str) {
        let mut apps = self
            .apps
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.postgres.unregister_file_routes(workload);
        apps.remove(workload);
    }

    pub(super) async fn routes(&self, workload: &str) -> anyhow::Result<Arc<HostRouteDelivery>> {
        let state = self
            .apps
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(workload)
            .map(Arc::clone)
            .context("application file routes are unbound")?;
        state
            .get_or_try_init(|| async {
                Ok(Arc::new(HostRouteDelivery::new(
                    self.postgres.file_routes(workload).await?,
                    Arc::clone(&self.postgres),
                    Arc::clone(&self.authorization),
                )))
            })
            .await
            .map(Arc::clone)
    }
}
