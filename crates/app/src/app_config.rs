//! Application facts supplied to host plugins through workload configuration.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// The route component's application configuration key.
pub const APP_CONFIG: &str = "wamn.app";

/// Maximum lifetime of cached environment status, subjects, and PATs in seconds.
pub const MAX_GRANT_CACHE_SECONDS: u32 = 60;

/// Deploy facts shared by an application's host plugins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AppConfig {
    pub org: wamn_registry::OrgId,
    pub project: wamn_registry::ProjectId,
    pub env: wamn_registry::EnvName,
    pub app: wamn_registry::AppName,
    /// Lifetime of cached environment status, subjects, and PATs, from 0 to 60 seconds.
    pub grant_cache_seconds: u32,
    /// Bound package connections that no component lists.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<AppConnection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub screen_topics: BTreeMap<
        wamn_package::canonical_name::CanonicalName,
        Vec<wamn_package::event_topic::EventTopic>,
    >,
    pub components: Vec<AppComponent>,
}

impl AppConfig {
    /// Permission references for the public operations deployed with this app.
    pub fn public_references(&self) -> impl Iterator<Item = &str> {
        self.components
            .iter()
            .flat_map(|component| &component.operations)
            .filter(|(_, operation)| operation.public)
            .map(|(operation, _)| operation)
            .chain(self.screen_topics.keys())
            .map(|operation| wamn_package::sealed_operation_reference(operation.as_str()))
    }

    pub fn has_component_connections(&self) -> bool {
        self.components
            .iter()
            .any(|component| component.edge_connections || !component.connections.is_empty())
    }
}

/// One component's dispatch identity, SQL schema and operation policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AppComponent {
    /// The sibling component name in the WorkloadDaemonSet.
    pub name: String,
    pub package: wamn_package::PackageName,
    /// The packages that `package` pins as bases, with the bases of those bases.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub base_packages: BTreeSet<wamn_package::PackageName>,
    pub digest: wamn_digest::Digest,
    pub connections: Vec<AppConnection>,
    /// Absent for a component that declares no SQL.
    pub schema: Option<String>,
    /// Allow calls to devices permitted for this application.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edge_connections: bool,
    /// Use the written join order in guest transactions for this component.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub written_join_order: bool,
    pub operations: BTreeMap<wamn_package::canonical_name::CanonicalName, AppOperation>,
}

impl AppComponent {
    /// Whether this component can publish topics of `package`.
    pub fn can_publish_as(&self, package: &wamn_package::PackageName) -> bool {
        &self.package == package || self.base_packages.contains(package)
    }
}

/// Subscription and execution identity of a private handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppHandler {
    pub package: wamn_package::PackageName,
    pub operation: wamn_package::local_operation::LocalOperation,
    pub topics: Vec<wamn_package::event_topic::EventTopic>,
    pub role: wamn_role::RoleName,
}

/// A captured model whose changes can affect a read.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadModel {
    pub package: wamn_package::PackageName,
    pub model: wamn_package::manifest::source_name::SourceName,
}

/// The host policy of one component export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AppOperation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handler: Option<AppHandler>,
    /// The sibling component name used for dispatch in the WorkloadDaemonSet.
    pub component: String,
    pub public: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_models: Option<BTreeSet<ReadModel>>,
    pub host_transaction: bool,
    /// SQL admission mode, preserving delete as a distinct operation type.
    /// Absent for exports without a package operation contract (such as palette nodes).
    #[serde(rename = "type")]
    pub type_: Option<AppOperationType>,
    pub idempotency_key: Option<String>,
    /// The compiled request element limit when the operation declares one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub envelope_maximum: Option<u32>,
    pub signed_result: Option<wamn_package::SignedFileReads>,
}

/// The SQL admission type of an application operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppOperationType {
    Read,
    Write,
    Delete,
}

impl AppOperationType {
    /// The SQL mode for a routed package operation.
    pub fn from_operation(operation: wamn_package::OperationType) -> Option<Self> {
        use wamn_package::OperationType;
        match operation {
            OperationType::EventHandler | OperationType::ScreenTopic => None,
            OperationType::Delete => Some(Self::Delete),
            read if read.is_read() => Some(Self::Read),
            _ => Some(Self::Write),
        }
    }
}

/// One connection declaration resolved by deploy, without runtime storage or secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AppConnection {
    pub name: wamn_package::canonical_name::CanonicalName,
    pub selector: wamn_package::ComponentConnectionAlias,
    pub connection_id: String,
    pub mode: wamn_package::ConnectionMode,
    pub interface: String,
    pub integration_type: wamn_registry::integration_code::IntegrationCode,
    pub runtime_type: wamn_connection_type::RuntimeType,
    pub target_type: String,
}

/// Look up one declared name on the exact workload sibling component.
pub fn binding<'a>(app: &'a AppConfig, component: &str, name: &str) -> Option<&'a AppConnection> {
    app.components
        .iter()
        .find(|entry| entry.name == component)?
        .connections
        .iter()
        .find(|binding| binding.name.as_str() == name)
}

/// Find the declared export on an exact workload sibling.
pub fn workflow_call<'a>(
    app: &'a AppConfig,
    sibling: &str,
    export: &wamn_package::canonical_name::CanonicalName,
) -> Option<(&'a AppComponent, &'a AppOperation)> {
    let component = app.components.iter().find(|item| item.name == sibling)?;
    let operation = component.operations.get(export)?;
    (operation.handler.is_none() && operation.component == sibling)
        .then_some((component, operation))
}

/// Validate an authored graph against this workload's available exports.
pub fn check_authored_workflow<'a>(
    app: &AppConfig,
    graph: &'a wamn_workflow_graph::WorkflowGraph,
    role: Option<&str>,
) -> Result<wamn_workflow_graph::authoring::Checked<'a>, wamn_workflow_graph::GraphError> {
    wamn_workflow_graph::authoring::check(graph, app.app.as_str(), role, |sibling, export| {
        let (component, operation) = workflow_call(app, sibling.as_str(), export)?;
        let palette = component.package.as_str() == wamn_package::PALETTE_PACKAGE_ID;
        Some(match operation.type_ {
            Some(AppOperationType::Write | AppOperationType::Delete) => true,
            type_ if !palette => type_.is_none(),
            _ => !matches!(
                component.name.as_str(),
                "wamn_palette-jsonata" | "wamn_palette-transform" | "wamn_palette-label-render"
            ),
        })
    })
}

/// Verify that every call in an enabled graph is available in the candidate workload.
pub fn check_workflow_references(
    app: &AppConfig,
    graph: &wamn_workflow_graph::WorkflowGraph,
) -> Result<(), wamn_workflow_graph::GraphError> {
    for (id, node) in &graph.nodes {
        if let wamn_workflow_graph::GraphNode::Call {
            sibling, export, ..
        } = node
            && workflow_call(app, sibling.as_str(), export).is_none()
        {
            return Err(wamn_workflow_graph::GraphError::InvalidDefinition {
                message: format!("node {id} names an unavailable sibling export"),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIBLING: &str = "shop-orders";
    const EXPORT: &str = "shop:orders/place@1.0.0";

    /// A candidate release whose `exports` lists each sibling and its exports.
    fn release(exports: &[(&str, &[&str])]) -> AppConfig {
        AppConfig {
            org: "acme".parse().unwrap(),
            project: "shop".parse().unwrap(),
            env: "dev".parse().unwrap(),
            app: "app".parse().unwrap(),
            grant_cache_seconds: 60,
            screen_topics: std::collections::BTreeMap::new(),
            connections: Vec::new(),
            components: exports
                .iter()
                .map(|(sibling, operations)| AppComponent {
                    name: (*sibling).to_owned(),
                    package: "shop".parse().unwrap(),
                    base_packages: BTreeSet::new(),
                    digest: wamn_digest::bytes_sha256(sibling.as_bytes()),
                    connections: Vec::new(),
                    schema: None,
                    edge_connections: false,
                    written_join_order: false,
                    operations: operations
                        .iter()
                        .map(|export| {
                            let operation = AppOperation {
                                handler: None,
                                component: (*sibling).to_owned(),
                                public: true,
                                read_models: None,
                                host_transaction: true,
                                type_: Some(AppOperationType::Write),
                                idempotency_key: None,
                                envelope_maximum: None,
                                signed_result: None,
                            };
                            (export.parse().unwrap(), operation)
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    #[test]
    fn workflow_calls_exclude_event_handlers() {
        let mut app = release(&[(SIBLING, &[EXPORT])]);
        let export = EXPORT.parse().unwrap();
        app.components[0]
            .operations
            .get_mut(&export)
            .unwrap()
            .handler = Some(AppHandler {
            package: "shop".parse().unwrap(),
            operation: "orders.place".parse().unwrap(),
            topics: vec!["shop.wamn.cdc.order.*".parse().unwrap()],
            role: "reader".parse().unwrap(),
        });
        assert!(workflow_call(&app, SIBLING, &export).is_none());
    }

    #[test]
    fn an_enabled_graph_refuses_a_release_without_its_sibling_or_export() {
        let graph = wamn_workflow_graph::WorkflowGraph::parse(&serde_json::json!({
            "format-version": "0.3", "graph-id": "place", "version": 1,
            "nodes": {
                "entry": {"entry": {"request": {"path": "/place"}}},
                "call": {"call": {"sibling": SIBLING, "export": EXPORT}},
                "response": {"response": {"status": 200}},
            },
            "edges": [{"from": "entry", "to": "call"}, {"from": "call", "to": "response"}],
        }))
        .unwrap();
        check_workflow_references(&release(&[(SIBLING, &[EXPORT])]), &graph).unwrap();
        for removed in [
            release(&[]),
            release(&[("shop-other", &[EXPORT])]),
            release(&[(SIBLING, &["shop:orders/cancel@1.0.0"])]),
        ] {
            assert!(check_workflow_references(&removed, &graph).is_err());
        }
    }
}
