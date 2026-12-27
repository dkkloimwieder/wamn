//! Invoke one admitted node through native dispatch and owned WIT values.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use tokio::time::Instant;
use tracing::Instrument as _;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_engine::invocation_trace::InvocationTrace;
use wamn_engine::operation::{ActiveScope, CallResult, call_operation, dispatch_guest_call};
use wash_runtime::engine::ctx::SharedCtx;
use wash_runtime::engine::dispatch::{DispatchTarget, GuestCall, GuestCallFuture};
use wash_runtime::wasmtime::component::{Accessor, Instance};

use crate::policy::EdgeFacts;

use super::native_workload::NativeApp;
use super::node_types;

/// The input and authority for one native node call.
pub struct NativeInvocation {
    pub operation: wamn_package::canonical_name::CanonicalName,
    pub context: node_types::NodeContext,
    /// The JSON input for dynamic routing. Nested known calls retain WIT values.
    pub input: String,
    /// The facts of this call that only the policy reads.
    pub facts: EdgeFacts,
    pub writes: crate::writes::Writes,
    pub publish: crate::topic::Caller,
    pub app: Arc<NativeApp>,
}

impl fmt::Debug for NativeInvocation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NativeInvocation")
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

struct NativeCall {
    request: NativeInvocation,
    result: CallResult<Result<node_types::Emission, node_types::NodeError>>,
    trace: InvocationTrace,
    scope_id: Box<str>,
    execution: InvocationExecution,
    /// `wamn.operation.instantiate`: open from the dispatch until the call
    /// begins, so it holds the store creation, the instantiation and the
    /// wait for an instance.
    instantiate: tracing::Span,
}

// End host work when guest execution or dispatch ends.
struct CloseScope<'a>(&'a InvocationExecution);

impl Drop for CloseScope<'_> {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl GuestCall for NativeCall {
    fn describe(&self) -> &str {
        self.request.operation.as_str()
    }

    fn deadline(&self) -> Duration {
        self.execution
            .deadline()
            .saturating_duration_since(Instant::now())
    }

    fn call(
        self: Box<Self>,
        accessor: &Accessor<SharedCtx>,
        instance: Instance,
    ) -> GuestCallFuture<'_> {
        let Self {
            request,
            result,
            trace,
            scope_id,
            execution,
            instantiate,
        } = *self;
        Box::pin(trace.run(async move {
            drop(instantiate);
            async move {
                let active_scope = ActiveScope::enter(accessor, Arc::from(scope_id.as_ref()));
                let _close = CloseScope(&execution);
                request
                    .app
                    .policy
                    .activate(active_scope.component_id(), &request)?;
                let _scope = accessor.with(|mut access| {
                    if let Ok(scopes) = access
                        .get()
                        .active_ctx
                        .try_get_plugin::<wamn_engine::invocation_scope::InvocationScopes>(
                        wamn_engine::invocation_scope::INVOCATION_SCOPES_ID,
                    ) {
                        let fact = &request.app.workload.facts_by_component_id
                            [active_scope.component_id()];
                        let call = Arc::new(wamn_plugin::log::EdgeInvocation {
                            component: fact.component.to_string(),
                            package: fact.target.package_id.to_string(),
                            digest: fact.component_digest,
                            operation: request.operation.to_string(),
                        });
                        let lifetime = scopes.enter(
                            scope_id.to_string(),
                            [
                                Box::new(call) as Box<dyn std::any::Any + Send + Sync>,
                                Box::new(request.writes),
                                Box::new(Arc::new(request.publish)),
                            ],
                            InvocationTrace::capture(),
                        )?;
                        scopes.set_execution(&scope_id, execution.clone())?;
                        return Ok(Some(lifetime));
                    }
                    Ok::<_, anyhow::Error>(None)
                })?;
                call_operation(
                    accessor,
                    instance,
                    &request.operation,
                    request.context,
                    request.input,
                    &execution,
                    result,
                )
                .await
            }
            .instrument(tracing::info_span!("wamn.operation.call"))
            .await
        }))
    }
}

/// The operation owner persists the raw result before it signs the response.
pub async fn invoke_raw(
    target: &DispatchTarget,
    warm: bool,
    deadline: Instant,
    request: NativeInvocation,
) -> anyhow::Result<Result<node_types::Emission, node_types::NodeError>> {
    request
        .app
        .workload
        .target_component(target)
        .context("dispatch target is outside the application")?;
    anyhow::ensure!(Instant::now() < deadline, "native-node-deadline-exceeded");
    let execution = InvocationExecution::new(deadline);
    let _close = CloseScope(&execution);
    dispatch_guest_call(target, deadline, warm, |result| NativeCall {
        request,
        result,
        // Native polls the guest call in a separate task.
        trace: InvocationTrace::capture(),
        scope_id: super::next_scope("native-invocation"),
        execution: execution.clone(),
        instantiate: tracing::info_span!("wamn.operation.instantiate"),
    })
    .await
}
