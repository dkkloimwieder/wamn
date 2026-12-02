//! Host request facts read from the route component's workload configuration.

use crate::invocation_scope::InvocationScopes;
use anyhow::Context as _;
use std::collections::HashMap;
use std::sync::Arc;
use wamn_app::app_config::{APP_CONFIG, AppConfig};
use wamn_app::ingress::{RoutePolicy, RouteProvider};
use wamn_package::canonical_name::CanonicalName;
use wamn_package::{AttachmentAuthPolicy, parse_attachment_auth_policy};
use wamn_routes::HTTP_ROUTES_CONFIG;
use wamn_routes::http_route_data::RouteDefinition;
use wash_runtime::engine::workload::WorkloadItem;

#[derive(Default)]
struct BoundApp(Option<Arc<AppConfig>>);

/// Decode the application outside the registry lock and retain it for later binds.
pub fn bind_app_config(
    scopes: &InvocationScopes,
    item: &WorkloadItem<'_>,
) -> anyhow::Result<Option<Arc<AppConfig>>> {
    let Some(document) = item.local_resources().config.get(APP_CONFIG) else {
        return Ok(None);
    };
    let app = if let Some(app) = bound_app_config(scopes, item.id()) {
        app
    } else {
        let app = match serde_json::from_str(document) {
            Ok(app) => Arc::new(app),
            Err(error) => {
                scopes.revoke(item.id());
                return Err(error.into());
            }
        };
        let existing = scopes.update::<BoundApp, _>(item.id(), |bound| {
            if let Some(existing) = &bound.0 {
                return Some(Arc::clone(existing));
            }
            bound.0 = Some(Arc::clone(&app));
            None
        });
        existing.unwrap_or(app)
    };
    scopes.bind_workload(item.id(), item.workload_id());
    Ok(Some(app))
}

/// Read the configuration retained during component binding.
pub fn bound_app_config(scopes: &InvocationScopes, component_id: &str) -> Option<Arc<AppConfig>> {
    scopes.read::<BoundApp, _>(component_id, |bound| bound.0.as_ref().map(Arc::clone))?
}

/// The application and route facts shared by host request readers.
#[derive(Debug)]
pub struct WorkloadRoutes {
    pub app: Arc<AppConfig>,
    routes: Vec<BoundRoute>,
    pub project_env_key: wamn_registry::ProjectEnvKey,
}

#[derive(Debug)]
struct BoundRoute {
    definition: RouteDefinition,
    policy: AttachmentAuthPolicy,
}

impl WorkloadRoutes {
    /// Read the HTTP route table for the bound application.
    pub fn read(config: &HashMap<String, String>, app: Arc<AppConfig>) -> anyhow::Result<Self> {
        let definitions: Vec<RouteDefinition> = serde_json::from_str(
            config
                .get(HTTP_ROUTES_CONFIG)
                .ok_or_else(|| anyhow::anyhow!("application workload has no HTTP route table"))?,
        )?;
        let mut routes = Vec::with_capacity(definitions.len());
        for definition in definitions {
            let policy =
                parse_attachment_auth_policy(&definition.auth_policy).with_context(|| {
                    format!(
                        "attachment {} has an invalid auth policy",
                        definition.attachment_id
                    )
                })?;
            routes.push(BoundRoute { definition, policy });
        }
        let project_env_key = wamn_registry::project_env_key(&app.org, &app.project, &app.env);
        Ok(Self {
            app,
            routes,
            project_env_key,
        })
    }

    fn attachment(&self, id: &CanonicalName) -> Option<&BoundRoute> {
        self.routes
            .iter()
            .find(|route| route.definition.attachment_id == id.as_str())
    }
}

impl RouteProvider for WorkloadRoutes {
    fn lookup(&self, method: &str, path: &str) -> Option<&RouteDefinition> {
        self.routes
            .iter()
            .map(|route| &route.definition)
            .find(|route| route.method == method && route.path == path)
    }

    fn definition(&self, id: &CanonicalName) -> Option<&RouteDefinition> {
        self.attachment(id).map(|route| &route.definition)
    }

    fn target(&self) -> &wamn_registry::ProjectEnvKey {
        &self.project_env_key
    }

    fn route(&self, id: &CanonicalName) -> Option<RoutePolicy<'_>> {
        let route = self.attachment(id)?;
        self.app.components.iter().find_map(|component| {
            component
                .operations
                .get(route.definition.sealed_operation_id.as_str())
        })?;
        Some(RoutePolicy {
            policy: &route.policy,
        })
    }
}
