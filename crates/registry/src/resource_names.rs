//! Resource names derived from catalog application and package names.

use wamn_digest::sha256;

/// The workload component that serves application HTTP routes.
pub const INGRESS_COMPONENT: &str = "ingress";

/// A scheduled application's service principal.
pub fn app_subject(key: &crate::ProjectEnvKey, package: &wamn_package::PackageName) -> String {
    format!("wamn-app-{key}--{package}")
}

/// The Helm release of one application.
pub fn app_release_name(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
    app: &crate::AppName,
) -> String {
    let hash = hex::encode(sha256(format!("{org}/{env}/{project}/{app}").as_bytes()));
    let slug: String = env.as_str().chars().take(crate::name::SLUG_LEN).collect();
    format!("r-{slug}-{}", &hash[..crate::name::HASH_LEN])
}

/// Name the durable pull consumer of an application's data-change workflow.
pub fn workflow_event_consumer(
    app: &crate::AppName,
    workflow_id: &wamn_package::canonical_name::CanonicalName,
) -> String {
    let identity = format!("{}:{app}{workflow_id}", app.as_str().len());
    format!("workflow_{}", hex::encode(sha256(identity.as_bytes())))
}
