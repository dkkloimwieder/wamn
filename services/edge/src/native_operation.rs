//! One export call of one admitted component, with a deadline.

use std::fmt;
use std::sync::Arc;

use anyhow::Context as _;
use tokio::time::Instant;
use wamn_component_policy::AdmittedComponent;

use crate::policy::EdgeFacts;

pub mod native_call;
pub mod native_workload;

use native_call::{NativeInvocation, invoke_raw};
use native_workload::NativeApp;

use wamn_engine::operation::{ambient_cli, next_scope, node_types};

/// One export call of one admitted component.
pub struct OperationCall<'a> {
    pub component: &'a AdmittedComponent,
    pub operation: &'a wamn_package::canonical_name::CanonicalName,
    pub context: node_types::NodeContext,
    pub input: &'a serde_json::Value,
    /// The facts of this call that only the policy reads.
    pub facts: EdgeFacts,
    pub writes: crate::writes::Writes,
    pub publish: crate::topic::Caller,
}

impl fmt::Debug for OperationCall<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OperationCall")
            .field("operation", &self.operation)
            .field("deadline_ms", &self.context.deadline_ms)
            .finish_non_exhaustive()
    }
}

/// Run the component export for an HTTP route or device call under its absolute deadline.
pub async fn invoke_operation(
    app: &Arc<NativeApp>,
    call: OperationCall<'_>,
    deadline: Instant,
) -> anyhow::Result<Result<node_types::Emission, node_types::NodeError>> {
    let id = app
        .workload
        .component_id(call.component)
        .context("native-node-component-fact-missing")?;
    let (target, warm) = app.dispatch_target(id)?;
    let json = serde_json::to_string(call.input).context("encode node input")?;
    invoke_raw(
        target,
        *warm,
        deadline,
        NativeInvocation {
            operation: call.operation.to_owned(),
            context: call.context,
            input: json,
            facts: call.facts,
            writes: call.writes,
            publish: call.publish,
            app: Arc::clone(app),
        },
    )
    .await
}
