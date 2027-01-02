//! Registry coordinates, resource names, and domain values.

use std::borrow::Cow;

pub mod configuration;
mod device_name;
mod env_app;
pub mod resource_names;

pub use device_name::{DeviceName, ParseDeviceNameError};
pub use env_app::{AppDefinition, AppName, EnvApps, ParseAppNameError, app_for_package};
pub mod identifiers;
pub mod instance_suffix;
pub mod integration_code;
pub mod name;
pub mod platform_domain;
mod types;

pub use name::project_env_key;
pub use types::{Env, Triple};
mod org_id;
mod project_id;
pub use org_id::{OrgId, ParseOrgIdError};
pub use project_id::{DEFAULT_PROJECT, ParseProjectIdError, ProjectId};

mod env_name;
mod project_env_key;
pub use env_name::{EnvName, ParseEnvNameError};
pub use project_env_key::{ParseProjectEnvKeyError, ProjectEnvKey};

/// The repository part of a Google Artifact Registry address.
#[derive(Debug)]
pub struct ArtifactRegistry<'a> {
    pub location: &'a str,
    pub project: &'a str,
    pub repository: &'a str,
}

/// Ignore paths within the repository.
pub fn artifact_registry(origin: &str) -> Option<ArtifactRegistry<'_>> {
    let mut parts = origin.split('/');
    let location = parts.next()?.strip_suffix("-docker.pkg.dev")?;
    let project = parts.next()?;
    let repository = parts.next()?;
    if location.is_empty() || project.is_empty() || repository.is_empty() {
        return None;
    }
    Some(ArtifactRegistry {
        location,
        project,
        repository,
    })
}

/// Name of the repository for an org's packages and components.
pub fn org_repository(org: &OrgId) -> String {
    format!("org-{org}")
}

/// Return the origin for the org's packages and components.
pub fn org_registry_origin(registry: &str, org: &OrgId) -> String {
    let repository = org_repository(org);
    match artifact_registry(registry) {
        Some(repo) => format!(
            "{}-docker.pkg.dev/{}/{repository}",
            repo.location, repo.project
        ),
        None => format!("{registry}/{repository}"),
    }
}

/// Return the package and component artifact bases for an org origin, in that order.
pub fn org_artifact_bases(origin: &str) -> (String, String) {
    (
        format!("{origin}/wamn/packages"),
        format!("{origin}/wamn/components"),
    )
}

/// Return the integration artifact base for a platform registry origin.
pub fn integration_artifact_base(origin: &str) -> String {
    format!("{origin}/wamn/integrations")
}

/// Return an explicit platform registry origin and its Docker credential lookup host.
pub fn platform_registry_location(origin: &str) -> (Cow<'_, str>, &str) {
    const DOCKER_HUB_INDEX: &str = "index.docker.io";

    let host = origin.split_once('/').map_or(origin, |(host, _)| host);
    match host {
        "docker.io" => (Cow::Borrowed(origin), DOCKER_HUB_INDEX),
        host if host == "localhost" || host.contains(['.', ':']) => (Cow::Borrowed(origin), host),
        _ => (Cow::Owned(format!("docker.io/{origin}")), DOCKER_HUB_INDEX),
    }
}

/// Whether native tools can use HTTP for this registry endpoint.
pub fn registry_is_loopback(registry: &str) -> bool {
    matches!(
        registry.split([':', '/']).next(),
        Some("localhost" | "127.0.0.1")
    ) || registry.starts_with("[::1]")
}

#[test]
fn org_registry_origins() {
    let org = "acme".parse().unwrap();
    for registry in [
        "us-central1-docker.pkg.dev/images/platform",
        "us-central1-docker.pkg.dev/images/platform/more/path",
    ] {
        assert_eq!(
            org_registry_origin(registry, &org),
            "us-central1-docker.pkg.dev/images/org-acme"
        );
    }
    assert_eq!(
        org_registry_origin("localhost:5001/platform", &org),
        "localhost:5001/platform/org-acme"
    );
}
