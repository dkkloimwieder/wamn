//! Host routes and ingress route data.

use std::sync::LazyLock;
use wamn_package::WORKFLOW_PACKAGE_ID;
use wamn_registry::AppName;

pub mod edge_call;
pub mod exposure;
mod host_route;
pub mod host_wire;
pub mod http_route_data;
pub mod read_query;
#[cfg(test)]
mod read_query_tests;
pub mod route_http;
mod route_identity;

pub use host_route::{
    HostAttachment, HostOperation, HostRoute, HostRouteAuthority, HostRouteContract, HostRouteSet,
    host_operations, host_route_path_prefix, is_granted_host_route_operation,
    is_host_route_operation,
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

/// Decode a header for ingress or return its name without the value.
pub fn header_text(name: &str, value: impl TryInto<http::HeaderValue>) -> Result<String, &str> {
    let value = value.try_into().map_err(|_| name)?;
    value.to_str().map(str::to_owned).map_err(|_| name)
}
