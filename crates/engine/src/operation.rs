//! Dispatch application operations through the workload's resolved component targets.

use crate::app::bind_app_config;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use anyhow::Context as _;
use tokio::sync::{OwnedRwLockReadGuard, RwLock as AsyncRwLock, oneshot};
use tokio::time::Instant;
use tracing::Instrument as _;
use wamn_app::app_config::AppConfig;
use wamn_app::native_routes::bounded_node_deadline_ms;
use wamn_app::result_signing::ResultSigningError;
use wamn_package::canonical_name::CanonicalName;
use wash_runtime::engine::ctx::SharedCtx;
use wash_runtime::engine::dispatch::{DispatchTarget, GuestCall, GuestCallFuture};
use wash_runtime::engine::workload::{ResolvedWorkload, WorkloadItem};
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::wasmtime::component::{Accessor, Instance, Val};
use wash_runtime::wit::{WitInterface, WitWorld};

use crate::invocation_scope::{InvocationExecution, InvocationScopes};
use crate::invocation_trace::InvocationTrace;

pub mod ambient_cli;
pub mod json;
pub mod logged;
pub mod native_call;

mod bindings {
    wash_runtime::wasmtime::component::bindgen!({
        path: "../../wit/wamn-node",
        world: "node",
        exports: { default: async },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}

pub use bindings::wamn::node::types as node_types;

/// The host plugin identifier for application operations.
pub const OPERATION_ID: &str = "wamn-operation";

impl From<ResultSigningError> for node_types::NodeError {
    fn from(ResultSigningError { code, message }: ResultSigningError) -> Self {
        Self::Terminal(node_types::ErrorDetail { message, code })
    }
}

/// Host plugin that retains application targets; SQL owns the operation interface.
pub struct WamnOperation {
    host: Arc<dyn HostPlugin>,
    scopes: Arc<InvocationScopes>,
    bindings: RwLock<HashMap<String, Route>>,
}

struct Route {
    workload: String,
    binding: Arc<AsyncRwLock<OperationBinding>>,
}

/// The route and its resolved targets for one workload.
pub struct OperationBinding {
    app: Arc<AppConfig>,
    targets: OnceLock<BTreeMap<String, ComponentTarget>>,
}

impl std::fmt::Debug for OperationBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperationBinding")
            .field("app", &self.app.app)
            .finish_non_exhaustive()
    }
}

struct ComponentTarget {
    dispatch: DispatchTarget,
    warm: bool,
}

impl std::fmt::Debug for WamnOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WamnOperation")
            .field("host", &self.host.id())
            .finish_non_exhaustive()
    }
}

impl WamnOperation {
    /// Delegate the operation WIT binding to its SQL owner, without a crate cycle.
    pub fn new(host: Arc<dyn HostPlugin>, scopes: Arc<InvocationScopes>) -> Self {
        Self {
            host,
            scopes,
            bindings: RwLock::default(),
        }
    }

    /// Invoke the operation on the exact configured sibling.
    #[expect(
        clippy::too_many_arguments,
        reason = "Dispatch needs both the route and sibling identities"
    )]
    pub async fn invoke_sibling(
        &self,
        route: &str,
        sibling: &str,
        scopes: &InvocationScopes,
        scope: Arc<str>,
        operation: CanonicalName,
        context: node_types::NodeContext,
        input: String,
    ) -> anyhow::Result<Result<node_types::Emission, node_types::NodeError>> {
        let binding = self.binding(route).context("operation binding missing")?;
        binding
            .invoke_sibling(sibling, scopes, scope, operation, context, input)
            .await
    }

    /// Register the route before its workload resolves the component targets.
    pub fn bind(&self, route: &str, workload: &str, app: Arc<AppConfig>) {
        let binding = Route {
            workload: workload.to_owned(),
            binding: Arc::new(AsyncRwLock::new(OperationBinding {
                app,
                targets: OnceLock::new(),
            })),
        };
        self.bindings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(route.to_owned(), binding);
    }

    /// Retain the route before admission can suspend for SQL.
    pub fn binding(&self, route: &str) -> Option<OwnedRwLockReadGuard<OperationBinding>> {
        self.bindings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(route)
            .and_then(|route| Arc::clone(&route.binding).try_read_owned().ok())
    }

    /// After ingress removes the route, wait for admitted requests before native teardown.
    pub async fn stop_after_requests<F: Future>(&self, workload: &str, stop: F) -> F::Output {
        let routes: Vec<_> = self
            .bindings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|route| route.workload == workload)
            .map(|route| Arc::clone(&route.binding))
            .collect();
        let mut exclusive = Vec::with_capacity(routes.len());
        for binding in routes {
            exclusive.push(binding.write_owned().await);
        }
        stop.await
    }
}

impl OperationBinding {
    /// Invoke an export under the authority already admitted by SQL.
    pub async fn invoke(
        &self,
        scopes: &InvocationScopes,
        scope: Arc<str>,
        operation: CanonicalName,
        context: node_types::NodeContext,
        input: String,
    ) -> anyhow::Result<Result<node_types::Emission, node_types::NodeError>> {
        let serving = self
            .app
            .components
            .iter()
            .find_map(|component| component.operations.get(&operation))
            .context("operation is not configured")?;
        self.invoke_sibling(&serving.component, scopes, scope, operation, context, input)
            .await
    }

    async fn invoke_sibling(
        &self,
        sibling: &str,
        scopes: &InvocationScopes,
        scope: Arc<str>,
        operation: CanonicalName,
        context: node_types::NodeContext,
        input: String,
    ) -> anyhow::Result<Result<node_types::Emission, node_types::NodeError>> {
        let deadline =
            Instant::now() + Duration::from_millis(bounded_node_deadline_ms(context.deadline_ms));
        self.target(sibling)?
            .call(scopes, scope, deadline, move |call| OperationInvocation {
                call,
                operation,
                context,
                input,
            })
            .await
    }

    fn target(&self, sibling: &str) -> anyhow::Result<&ComponentTarget> {
        self.targets
            .get()
            .and_then(|targets| targets.get(sibling))
            .context("operation dispatch target missing")
    }
}

impl ComponentTarget {
    async fn call<T: Send + 'static, C: GuestCall>(
        &self,
        scopes: &InvocationScopes,
        scope: Arc<str>,
        deadline: Instant,
        guest_call: impl FnOnce(ScopedCall<T>) -> C,
    ) -> anyhow::Result<T> {
        scopes.set_execution(&scope, InvocationExecution::new(deadline))?;
        let execution = scopes
            .execution(&scope)
            .context("operation scope missing")?;
        dispatch_guest_call(&self.dispatch, execution.deadline(), self.warm, |result| {
            guest_call(ScopedCall {
                scope,
                execution,
                trace: InvocationTrace::capture(),
                result,
            })
        })
        .await
    }
}

#[async_trait::async_trait]
impl HostPlugin for WamnOperation {
    fn id(&self) -> &'static str {
        OPERATION_ID
    }

    fn world(&self) -> WitWorld {
        WitWorld {
            imports: HashSet::from([WitInterface::from("wamn:operation/operation@0.1.0")]),
            exports: HashSet::new(),
        }
    }

    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        interfaces: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        if let Some(app) = bind_app_config(&self.scopes, item).context("decode wamn.app")? {
            let WorkloadItem::Component(component) = &*item else {
                anyhow::bail!("operation authority requires a route component");
            };
            self.bind(component.id(), component.workload_id(), app);
        }
        item.add_plugin(self.host.id(), Arc::clone(&self.host) as _);
        self.host.on_workload_item_bind(item, interfaces).await
    }

    async fn on_workload_resolved(
        &self,
        workload: &ResolvedWorkload,
        component_id: &str,
    ) -> anyhow::Result<()> {
        let Some(binding) = self.binding(component_id) else {
            return Ok(());
        };
        let components = workload.components();
        let components = components.read().await;
        let ids = binding
            .app
            .components
            .iter()
            .map(|component| {
                let id = components
                    .iter()
                    .find(|(_, sibling)| sibling.name() == component.name)
                    .map(|(id, _)| Arc::clone(id))
                    .context("configured application component missing from workload")?;
                Ok((component.name.clone(), id))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        drop(components);
        let mut targets = BTreeMap::new();
        for (name, id) in ids {
            targets.insert(
                name,
                ComponentTarget {
                    dispatch: workload.dispatch_target(&id, self.id()).await?,
                    warm: workload
                        .warm_instance_policy(&id)
                        .await
                        .keeps_instances_warm(),
                },
            );
        }
        binding
            .targets
            .set(targets)
            .map_err(|_| anyhow::anyhow!("operation targets already resolved"))
    }

    async fn on_workload_unbind(
        &self,
        workload_id: &str,
        interfaces: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        self.bindings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, binding| binding.workload != workload_id);
        self.host.on_workload_unbind(workload_id, interfaces).await
    }
}

struct ScopedCall<T> {
    scope: Arc<str>,
    execution: InvocationExecution,
    trace: InvocationTrace,
    result: CallResult<T>,
}

/// The reply channel and instance retirement state for a guest call.
#[derive(Debug)]
pub struct CallResult<T> {
    warm: bool,
    reply: oneshot::Sender<T>,
    retired: Arc<AtomicBool>,
    component_start: Option<tracing::Span>,
}

/// Dispatch a guest call and wait for its reply within the invocation deadline.
pub async fn dispatch_guest_call<T: Send + 'static, C: GuestCall>(
    target: &DispatchTarget,
    deadline: Instant,
    warm: bool,
    guest_call: impl FnOnce(CallResult<T>) -> C,
) -> anyhow::Result<T> {
    let (reply, response) = oneshot::channel();
    let retired = Arc::new(AtomicBool::new(false));
    let call = guest_call(CallResult {
        warm,
        reply,
        retired: Arc::clone(&retired),
        component_start: Some(tracing::info_span!("wamn.component.start")),
    });
    tokio::time::timeout_at(deadline, async {
        let result = target.dispatch(call).await;
        if !retired.load(Ordering::SeqCst) {
            result.context("dispatch application component")?;
        }
        response
            .await
            .context("component dispatch returned no result")
    })
    .await
    .context("component dispatch deadline elapsed")?
}

impl<T> CallResult<T> {
    fn send(self, accessor: &Accessor<SharedCtx>, answer: T) -> anyhow::Result<()> {
        self.reply
            .send(answer)
            .map_err(|_| anyhow::anyhow!("guest response abandoned"))?;
        if self.warm && accessor.with(|mut access| !access.get().table.is_empty()) {
            // Reusing the store can alias a retained guest handle to a new resource.
            let resources = accessor.with(|mut access| std::mem::take(&mut access.get().table));
            drop(resources);
            self.retired.store(true, Ordering::SeqCst);
            anyhow::bail!("guest completed with retained resources; retire instance");
        }
        Ok(())
    }
}

struct OperationInvocation {
    call: ScopedCall<Result<node_types::Emission, node_types::NodeError>>,
    operation: CanonicalName,
    context: node_types::NodeContext,
    input: String,
}

/// Restore the native identity before an instance can serve another invocation.
pub struct ActiveScope<'a> {
    accessor: &'a Accessor<SharedCtx>,
    component: Arc<str>,
}

impl std::fmt::Debug for ActiveScope<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveScope")
            .field("component", &self.component)
            .finish_non_exhaustive()
    }
}

impl<'a> ActiveScope<'a> {
    /// Set the component identity to the invocation scope.
    pub fn enter(accessor: &'a Accessor<SharedCtx>, scope: Arc<str>) -> Self {
        let component = accessor
            .with(|mut access| std::mem::replace(&mut access.get().active_ctx.component_id, scope));
        Self {
            accessor,
            component,
        }
    }

    /// Return the component identity from before the invocation.
    pub fn component_id(&self) -> &str {
        &self.component
    }
}

impl Drop for ActiveScope<'_> {
    fn drop(&mut self) {
        self.accessor.with(|mut access| {
            std::mem::swap(
                &mut access.get().active_ctx.component_id,
                &mut self.component,
            );
        });
    }
}

/// The verified event passed to a handler export.
pub struct EventInput {
    pub message_id: String,
    pub app: Option<String>,
    /// The edge device that published a topic message, in place of `app`.
    pub device: Option<String>,
    pub subject: String,
    pub body: String,
    /// The full name of the received topic, without wildcards.
    pub topic: String,
}

impl std::fmt::Debug for EventInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventInput").finish_non_exhaustive()
    }
}

struct HandlerInvocation {
    call: ScopedCall<Option<&'static str>>,
    operation: CanonicalName,
    input: EventInput,
}

impl OperationBinding {
    pub async fn invoke_handler(
        &self,
        sibling: &str,
        scopes: &InvocationScopes,
        scope: Arc<str>,
        operation: CanonicalName,
        input: EventInput,
        deadline: Instant,
    ) -> anyhow::Result<Option<&'static str>> {
        self.target(sibling)?
            .call(scopes, scope, deadline, move |call| HandlerInvocation {
                call,
                operation,
                input,
            })
            .await
    }
}

impl GuestCall for HandlerInvocation {
    fn describe(&self) -> &str {
        self.operation.as_str()
    }

    fn deadline(&self) -> Duration {
        self.call
            .execution
            .deadline()
            .saturating_duration_since(Instant::now())
    }

    fn call(
        self: Box<Self>,
        accessor: &Accessor<SharedCtx>,
        instance: Instance,
    ) -> GuestCallFuture<'_> {
        let Self {
            call,
            operation,
            input,
        } = *self;
        let ScopedCall {
            scope,
            execution,
            trace,
            mut result,
        } = call;
        Box::pin(trace.run(async move {
            let _active = ActiveScope::enter(accessor, scope);
            drop(result.component_start.take());
            let run = operation_run(accessor, instance, &operation)?;
            let arguments = [Val::Record(vec![
                ("message-id".into(), Val::String(input.message_id)),
                (
                    "app".into(),
                    Val::Option(input.app.map(|app| Box::new(Val::String(app)))),
                ),
                (
                    "device".into(),
                    Val::Option(input.device.map(|device| Box::new(Val::String(device)))),
                ),
                ("subject".into(), Val::String(input.subject)),
                ("body".into(), Val::String(input.body)),
                ("topic".into(), Val::String(input.topic)),
            ])];
            let mut results = [Val::Bool(false)];
            execution
                .run(
                    run.call_concurrent(accessor, &arguments, &mut results)
                        .instrument(tracing::info_span!("wamn.component.invoke")),
                )
                .await
                .context("handler invocation ended")??;
            // Only WIT case names may leave the invocation.
            let failure = match &results[0] {
                Val::Result(Ok(None)) => None,
                Val::Result(Err(Some(error))) => {
                    let Val::Variant(name, _) = error.as_ref() else {
                        anyhow::bail!("invalid handler error");
                    };
                    Some(match name.as_str() {
                        "invalid-input" => "invalid-input",
                        "terminal" => "terminal",
                        "retryable" => "retryable",
                        "rate-limited" => "rate-limited",
                        "cancelled" => "cancelled",
                        _ => anyhow::bail!("unknown handler error"),
                    })
                }
                _ => anyhow::bail!("invalid handler result"),
            };
            result.send(accessor, failure)?;
            Ok(failure)
        }))
    }
}

fn operation_run(
    accessor: &Accessor<SharedCtx>,
    instance: Instance,
    operation: &CanonicalName,
) -> anyhow::Result<wash_runtime::wasmtime::component::Func> {
    accessor.with(|mut access| {
        let handler = instance
            .get_export_index(&mut access, None, operation.as_str())
            .context("component has no operation export")?;
        let export = instance
            .get_export_index(&mut access, Some(&handler), "run")
            .context("operation has no run entrypoint")?;
        instance
            .get_func(&mut access, export)
            .context("operation run is not a function")
    })
}

impl GuestCall for OperationInvocation {
    fn describe(&self) -> &str {
        self.operation.as_str()
    }

    fn deadline(&self) -> Duration {
        self.call
            .execution
            .deadline()
            .saturating_duration_since(Instant::now())
    }

    fn call(
        self: Box<Self>,
        accessor: &Accessor<SharedCtx>,
        instance: Instance,
    ) -> GuestCallFuture<'_> {
        let Self {
            call,
            operation,
            context,
            input,
        } = *self;
        let ScopedCall {
            scope,
            execution,
            trace,
            result,
        } = call;
        Box::pin(trace.run(async move {
            let _active = ActiveScope::enter(accessor, scope);
            call_operation(
                accessor, instance, &operation, context, input, &execution, result,
            )
            .await
        }))
    }
}

/// Call the operation export, send its result, and retire a warm instance that retained resources.
pub async fn call_operation(
    accessor: &Accessor<SharedCtx>,
    instance: Instance,
    operation: &CanonicalName,
    context: node_types::NodeContext,
    input: String,
    execution: &InvocationExecution,
    mut result: CallResult<Result<node_types::Emission, node_types::NodeError>>,
) -> anyhow::Result<Option<&'static str>> {
    drop(result.component_start.take());
    let run = operation_run(accessor, instance, operation)?;
    let ty = accessor
        .with(|mut access| run.ty(&mut access).params().nth(1).map(|(_, ty)| ty))
        .context("operation has no input")?;
    let input = if ty == wash_runtime::wasmtime::component::Type::String {
        Ok(Val::String(input))
    } else {
        serde_json::from_str(&input)
            .map_err(anyhow::Error::from)
            .and_then(|value| json::input(&ty, &value))
    };
    let outcome = match input {
        Ok(input) => {
            let arguments = [native_call::context_value(context), input];
            let mut results = [Val::Bool(false)];
            execution
                .run(
                    run.call_concurrent(accessor, &arguments, &mut results)
                        .instrument(tracing::info_span!("wamn.component.invoke")),
                )
                .await
                .context("operation invocation ended")??;
            json::emission(&results[0])?
        }
        Err(error) => Err(node_types::NodeError::InvalidInput(
            node_types::ErrorDetail {
                code: Some("invalid_input".into()),
                message: error.to_string(),
            },
        )),
    };
    let refused = outcome.is_err().then_some("handler");
    result.send(accessor, outcome)?;
    Ok(refused)
}

static NEXT_TARGET: AtomicU64 = AtomicU64::new(0);

/// Allocate a process-local invocation scope under its component's identity.
pub fn next_scope(component: &str) -> Box<str> {
    format!(
        "{component}#{}",
        NEXT_TARGET.fetch_add(1, Ordering::Relaxed)
    )
    .into()
}

#[cfg(test)]
mod stop_tests;
