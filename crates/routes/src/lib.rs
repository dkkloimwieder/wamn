//! Host routes and ingress route data.

use std::sync::LazyLock;
use wamn_package::WORKFLOW_PACKAGE_ID;
use wamn_registry::AppName;

pub mod exposure;
mod host_route;
pub mod host_wire;
#[path = "http_route_data/mod.rs"]
pub mod http_route_data;
pub mod read_query;
#[cfg(test)]
mod read_query_tests;
mod route_identity;

pub use host_route::{
    HostAttachment, HostOperation, HostRoute, HostRouteAuthority, HostRouteContract, HostRouteSet,
    host_operations, host_route_package, host_route_path_prefix, host_route_version,
    is_granted_host_route_operation, is_host_route_operation,
};
pub use route_identity::{route_attachment_id, route_path};

/// The route configuration key read by the host at bind.
pub const HTTP_ROUTES_CONFIG: &str = "wamn.http.routes";

/// Maximum request body size in bytes for buffered host routes.
pub const HOST_ROUTE_BODY_LIMIT: usize = 1024 * 1024;

/// The native ingress path reserved for an application's Request workflows.
pub fn workflow_http_prefix(app: &AppName) -> String {
    format!("/api/{app}/flow")
}

/// The grant reference that persists across versions and Request paths.
pub fn workflow_permission(app: &AppName, id: &str) -> String {
    static PACKAGE_WIT_NAME: LazyLock<String> =
        LazyLock::new(|| WORKFLOW_PACKAGE_ID.replace('_', "-"));
    format!("{}:{app}/{id}", PACKAGE_WIT_NAME.as_str())
}
