//! Manifest context used by the edge runtime and test fixtures.

use std::sync::Arc;
use wamn_component_policy::{AdmittedComponent, verify_stored_effect_projection};
use wamn_edge_document::{AdmittedServingManifest, ServingManifest};

/// The project and environment a host serves, from the host configuration.
///
/// The serving manifest carries neither of them (R1). The host derives the
/// project from its `(org, project, environment)` coordinate, and every reader
/// takes it from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseTarget {
    /// The composed `org--env--project` key of the project environment.
    pub project_env_key: wamn_registry::ProjectEnvKey,
    /// The short environment name, such as `dev`.
    pub env: wamn_registry::EnvName,
}

impl ReleaseTarget {
    /// A target of one project and environment.
    pub fn new(project_env_key: wamn_registry::ProjectEnvKey, env: wamn_registry::EnvName) -> Self {
        Self {
            project_env_key,
            env,
        }
    }
}

/// Manifest facts retained until their owning readers leave the release document.
#[derive(Debug)]
pub struct ServingContext {
    pub(crate) admitted_manifest: AdmittedServingManifest,
    target: ReleaseTarget,
    components: Arc<[AdmittedComponent]>,
}

impl ServingContext {
    /// Bind an admitted manifest to its deployment coordinate.
    pub fn new(
        admitted_manifest: AdmittedServingManifest,
        target: ReleaseTarget,
    ) -> anyhow::Result<Self> {
        let components = admitted_manifest
            .manifest()
            .admitted_components(&target.project_env_key)?;
        for component in &components {
            verify_stored_effect_projection(component)?;
        }
        Ok(Self {
            admitted_manifest,
            target,
            components: components.into(),
        })
    }

    /// The manifest retained by this reader.
    pub fn manifest(&self) -> &ServingManifest {
        self.admitted_manifest.manifest()
    }
    /// The deployment coordinate.
    pub fn target(&self) -> &ReleaseTarget {
        &self.target
    }
    /// The component facts admitted once for this context.
    pub fn components(&self) -> &Arc<[AdmittedComponent]> {
        &self.components
    }
}
