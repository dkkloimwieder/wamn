//! Node roles that keep project databases and environment hosts on their own nodes.
//!
//! A role node carries the label and the `NoSchedule` taint `wamn.dev/role=<role>`.
//! Only the pods of that role select the label and tolerate the taint.
//! The other pods need no selector: the taints keep them on the platform nodes.

use serde_json::{Value, json};

/// The node label and taint key that names the role of a node.
const ROLE_KEY: &str = "wamn.dev/role";

/// The node role of a pod that has its own nodes.
#[derive(Debug, Clone, Copy)]
pub(crate) enum NodeRole {
    /// Every CloudNativePG instance of a project database.
    Database,
    /// The environment host pods.
    Host,
}

/// Set the node selector and taint toleration of `role` in chart placement values.
pub(crate) fn place(placement: &mut Value, role: NodeRole) {
    let role = match role {
        NodeRole::Database => "database",
        NodeRole::Host => "host",
    };
    placement["nodeSelector"] = json!({ ROLE_KEY: role });
    placement["tolerations"] = json!([
        {"key": ROLE_KEY, "operator": "Equal", "value": role, "effect": "NoSchedule"}
    ]);
}
