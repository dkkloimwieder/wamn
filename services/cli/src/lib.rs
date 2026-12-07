//! Local builds and clients of authenticated control routes.

pub mod app_verbs;
pub mod artifact_verbs;
pub mod build_verbs;
pub mod component_verbs;
pub mod dev;
pub mod identity_verbs;
pub mod integration_verbs;
mod operation_verbs;
pub mod package_verbs;
pub mod platform_verbs;
pub mod provisioning_verbs;
pub mod role_verbs;
mod route_request;
pub mod schema_verbs;
pub mod session;
#[cfg(target_os = "linux")]
pub mod web;
pub mod workflow_verbs;

pub mod env_requests;

#[doc(inline)]
pub use session::app::AppClient;
