//! Host-attested connection invocations and application authorization.

use std::sync::Arc;
use wamn_app::app_config::{AppConfig, AppConnection};
use wamn_authority::effect_span::EffectGraph;

/// Host-attested identity of one component invocation.
///
/// `component` is the name the catalog admitted the executing component under,
/// and `operation` is the operation called on it. Both
/// come from the driver, never from the guest. The operation identifies the
/// authorized export; an effect span records the host function separately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionInvocation {
    /// Where the invocation entered the release, unchanged by nested calls.
    pub entry: InvocationEntry,
    pub package_id: wamn_package::PackageName,
    pub component_digest: wamn_digest::Digest,
    pub component: wamn_package::canonical_name::CanonicalName,
    pub operation: wamn_package::canonical_name::CanonicalName,
}

impl ConnectionInvocation {
    /// Resolve a host connection declared by the executing component.
    pub fn connection<'a>(
        &self,
        app: &'a AppConfig,
        alias: &wamn_package::canonical_name::CanonicalName,
    ) -> Option<&'a AppConnection> {
        let name = self.authorized_component_name(app)?;
        wamn_app::app_config::binding(app, name, alias.as_str())
    }

    /// Identify the executing component only if it declares this operation.
    pub fn authorized_component_name<'a>(&self, app: &'a AppConfig) -> Option<&'a str> {
        Some(&self.authorized_component(app)?.name)
    }

    pub fn authorized_component<'a>(
        &self,
        app: &'a AppConfig,
    ) -> Option<&'a wamn_app::app_config::AppComponent> {
        let component = app.components.iter().find(|component| {
            component.package == self.package_id
                && component.digest == self.component_digest
                && component.name == self.component.as_str()
        })?;
        component.operations.get(&self.operation)?;
        Some(component)
    }

    /// Build call authority from the configured operation and its exact sibling.
    pub fn for_operation(
        app: &AppConfig,
        operation: &wamn_package::canonical_name::CanonicalName,
    ) -> anyhow::Result<Self> {
        use anyhow::Context as _;
        let (component, policy) = app
            .components
            .iter()
            .find_map(|component| {
                component
                    .operations
                    .get(operation)
                    .map(|policy| (component, policy))
            })
            .context("operation component missing")?;
        anyhow::ensure!(
            component.name == policy.component,
            "operation component disagrees"
        );
        let name: wamn_package::canonical_name::CanonicalName = component.name.parse()?;
        Ok(Self {
            entry: InvocationEntry::Route,
            package_id: component.package.clone(),
            component_digest: component.digest,
            component: name,
            operation: operation.clone(),
        })
    }

    /// The span coordinates of this invocation. A route has no graph
    /// position, so it records the graph keys empty.
    pub fn effect_graph(&self) -> EffectGraph<'_> {
        let (graph_id, graph_version, node_id, occurrence) = match self.entry.graph() {
            None => ("", 0, "", 0),
            Some(position) => (
                position.graph_id.as_str(),
                position.graph_version,
                position.node_id.as_str(),
                position.occurrence,
            ),
        };
        EffectGraph {
            package_id: &self.package_id,
            graph_id,
            graph_version,
            node_id,
            occurrence,
            component_digest: Some(&self.component_digest),
            component_name: self.component.as_str(),
            operation: self.operation.as_str(),
        }
    }
}

/// Where one invocation entered the release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvocationEntry {
    /// A route called the origin export once. The origin names the route.
    Route,
    /// A Data change handler.
    Handler,
    /// One node occurrence of an exact graph version.
    Graph(GraphPosition),
}

impl InvocationEntry {
    /// The graph position, or `None` for a route or handler.
    pub fn graph(&self) -> Option<&GraphPosition> {
        match self {
            Self::Route | Self::Handler => None,
            Self::Graph(position) => Some(position),
        }
    }
}

/// One node occurrence of an exact graph version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphPosition {
    /// The immutable graph hash frozen on the run.
    pub graph_hash: wamn_digest::Digest,
    /// The application that owns the graph.
    pub app: wamn_registry::AppName,
    pub graph_id: wamn_package::canonical_name::CanonicalName,
    pub graph_version: u32,
    pub node_id: wamn_package::canonical_name::CanonicalName,
    pub occurrence: u32,
    pub configuration: Arc<
        std::collections::BTreeMap<wamn_package::canonical_name::CanonicalName, serde_json::Value>,
    >,
}
