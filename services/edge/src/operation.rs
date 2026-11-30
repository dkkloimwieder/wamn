//! HTTP and device calls use one operation boundary over the edge's durable store.

use crate::app::EdgeApp;
use crate::native_operation::{OperationCall, invoke_operation};
use crate::policy::EdgeFacts;
use crate::release::EdgeRelease;
use crate::store::{Claim as EdgeClaim, EdgeStore};
use anyhow::Context as _;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{authorize_registered_operation, bounded_node_deadline_ms};
use wamn_edge_document::ServingRoute;
use wamn_engine::entry_operation::operation::{self, Refusal};
use wamn_engine::entry_operation::postgres_types::PgError;
use wamn_engine::operation::logged::{
    self, Claim, Entry, LoggedOperation, NodeOutcome, Settlement, SettlementError,
};
use wamn_engine::operation::node_types::{self, ErrorDetail, NodeError};
use wamn_package::canonical_name::CanonicalName;
use wash_runtime::engine::ctx::{ActiveCtx, extract_active_ctx};
use wash_runtime::engine::workload::WorkloadItem;
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::wasmtime::component::{Accessor, HasData, Resource, ResourceTable};
use wash_runtime::wit::{WitInterface, WitWorld};

pub const EDGE_OPERATION_ID: &str = "wamn-edge-operation";

#[derive(Debug)]
pub struct EdgeOperation {
    release: Arc<EdgeRelease>,
    app: Arc<EdgeApp>,
    store: EdgeStore,
    org: wamn_registry::OrgId,
    ingress_memory_bytes: usize,
    scopes: Arc<wamn_engine::invocation_scope::InvocationScopes>,
}

#[derive(Debug, Clone)]
struct AuthorizedCall {
    component: usize,
    operation: CanonicalName,
    caller: Option<AuthenticatedCaller>,
}

#[derive(Debug)]
struct Open {
    authorized: AuthorizedCall,
    settled: bool,
}

impl EdgeOperation {
    pub fn new(
        release: Arc<EdgeRelease>,
        app: Arc<EdgeApp>,
        store: EdgeStore,
        org: wamn_registry::OrgId,
        ingress_memory_bytes: u64,
        scopes: Arc<wamn_engine::invocation_scope::InvocationScopes>,
    ) -> Self {
        Self {
            release,
            app,
            store,
            org,
            ingress_memory_bytes: usize::try_from(ingress_memory_bytes).unwrap_or(usize::MAX),
            scopes,
        }
    }

    fn write_route(&self, attachment_id: &CanonicalName) -> Result<&ServingRoute, Refusal> {
        let manifest = self.release.release().manifest();
        let attachment = manifest
            .attachment(attachment_id)
            .ok_or(Refusal::UnknownOperation)?;
        manifest
            .route(
                &attachment.package_id,
                &attachment.component,
                &attachment.operation,
            )
            .ok_or(Refusal::UnknownOperation)
    }

    fn authorize(
        &self,
        caller: Option<AuthenticatedCaller>,
        operation: CanonicalName,
        write_route: Option<&ServingRoute>,
    ) -> Result<AuthorizedCall, Refusal> {
        if let Some(route) = write_route {
            if route.operation != operation {
                return Err(Refusal::UnknownOperation);
            }
            if route.type_.is_read() {
                return Err(Refusal::ReadsClaimNothing);
            }
        }
        let (component, fact) = self
            .release
            .components()
            .iter()
            .enumerate()
            .filter(|(_, component)| {
                write_route.is_none_or(|route| {
                    component.target.package_id == route.package_id
                        && component.component == route.component
                })
            })
            .find_map(|(index, component)| {
                component.operation(&operation).map(|fact| (index, fact))
            })
            .ok_or(Refusal::UnknownOperation)?;
        authorize_registered_operation(caller.as_ref(), fact.registered_operation.as_ref())
            .map_err(|_| Refusal::GrantDenied)?;
        if caller.as_ref().is_some_and(|caller| {
            self.release
                .release()
                .manifest()
                .attachment(caller.attachment_id())
                .is_none()
        }) {
            return Err(Refusal::InvalidCaller);
        }
        Ok(AuthorizedCall {
            component,
            operation,
            caller,
        })
    }

    async fn invoke(
        &self,
        authorized: AuthorizedCall,
        context: node_types::NodeContext,
        input: &serde_json::Value,
    ) -> anyhow::Result<Result<node_types::Emission, node_types::NodeError>> {
        let deadline =
            Instant::now() + Duration::from_millis(bounded_node_deadline_ms(context.deadline_ms));
        let component = &self.release.components()[authorized.component];
        invoke_operation(
            &self.app.native,
            OperationCall {
                component,
                operation: &authorized.operation,
                context,
                input,
                facts: EdgeFacts::entry(authorized.caller),
            },
            deadline,
        )
        .await
    }

    /// The device calls the same admission, claim, typed export and completion as HTTP.
    pub(crate) async fn sample(
        &self,
        caller: AuthenticatedCaller,
        key: &str,
        captured_at: &str,
        input: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let route = self
            .write_route(caller.attachment_id())
            .map_err(|error| anyhow::anyhow!("device attachment refused: {error:?}"))?;
        let operation = &route.operation;
        let authorized = self
            .authorize(Some(caller), operation.clone(), Some(route))
            .map_err(|error| anyhow::anyhow!("device admission refused: {error:?}"))?;
        let mut body = input[0].clone();
        body.as_object_mut()
            .context("device request is not an object")?
            .remove("request_id");
        let request = wamn_digest::canonical_json_sha256(&body);
        let claim = self
            .store
            .claim(&self.org, operation, key, request.as_bytes())
            .await?;
        let id = match claim {
            EdgeClaim::New(id) => id,
            EdgeClaim::Finished(_) => return Ok(()),
            EdgeClaim::InProgress | EdgeClaim::OutcomeUnknown | EdgeClaim::Conflict => {
                anyhow::bail!("device claim refused: {claim:?}");
            }
        };
        let result = async {
            let context = node_types::NodeContext {
                graph_id: String::new(),
                graph_version: 0,
                node_id: String::new(),
                delivery_id: uuid::Uuid::new_v4().to_string(),
                input_port: None,
                occurrence: 0,
                traceparent: None,
                tracestate: None,
                deadline_ms: Some(wamn_app::MAX_HOST_CALL_MS),
                config: "null".into(),
            };
            let outcome = self.invoke(authorized, context, input).await?;
            let emission = match outcome {
                Ok(emission) => emission,
                Err(error) => {
                    anyhow::bail!("device operation refused: {error:?}");
                }
            };
            let mut results: Vec<serde_json::Value> = serde_json::from_str(&emission.payload)?;
            anyhow::ensure!(
                results.len() == 1 && results[0]["request_id"].as_str() == Some(key),
                "device result does not match its request"
            );
            let mut result = results.remove(0);
            result
                .as_object_mut()
                .context("device result is not an object")?
                .remove("request_id");
            if result.get("error").is_some() {
                anyhow::bail!("device operation refused the sample");
            }
            let Some(body) = result.get("value") else {
                anyhow::bail!("device operation returned no sample");
            };
            self.store
                .complete(
                    id,
                    &serde_json::to_string(&result)?,
                    Some((captured_at, body)),
                )
                .await
        }
        .await;
        if result.is_err()
            && let Err(error) = self.store.release(id).await
        {
            tracing::warn!(%key, claim_id = id, %error, "could not release the device claim");
        }
        result
    }
}

#[async_trait::async_trait]
impl HostPlugin for EdgeOperation {
    fn id(&self) -> &'static str {
        EDGE_OPERATION_ID
    }
    fn world(&self) -> WitWorld {
        WitWorld {
            imports: HashSet::from([WitInterface::from("wamn:operation/operation@0.1.0")]),
            exports: HashSet::new(),
        }
    }
    async fn on_workload_unbind(&self, workload: &str, _: WitInterfaces<'_>) -> anyhow::Result<()> {
        self.scopes.revoke_workload(workload);
        Ok(())
    }

    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        interfaces: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        self.scopes
            .bind_routes(item.id(), Arc::clone(&self.release) as _);
        self.scopes.bind_workload(item.id(), item.workload_id());
        item.add_plugin(
            wamn_engine::invocation_scope::INVOCATION_SCOPES_ID,
            Arc::clone(&self.scopes) as _,
        );
        if interfaces.contains("wamn", "operation", &["operation"]) {
            operation::add_to_linker::<_, EdgeOperationHost>(item.linker()?, extract_active_ctx)?;
        }
        Ok(())
    }
}

struct EdgeOperationHost;
impl HasData for EdgeOperationHost {
    type Data<'a> = ActiveCtx<'a>;
}

#[derive(Debug, Default, Clone)]
struct StoreOperation(Arc<tokio::sync::Mutex<Option<Open>>>);
fn state(table: &mut ResourceTable) -> wash_runtime::wasmtime::Result<StoreOperation> {
    if !table.iter_mut().any(|entry| entry.is::<StoreOperation>()) {
        table.push(StoreOperation::default())?;
    }
    Ok(table
        .iter_mut()
        .find_map(|entry| entry.downcast_ref::<StoreOperation>())
        .expect("store operation exists")
        .clone())
}
fn plugin<T: 'static + Send>(
    accessor: &Accessor<T, EdgeOperationHost>,
) -> wash_runtime::wasmtime::Result<(Arc<EdgeOperation>, StoreOperation)> {
    accessor.with(|mut access| {
        let ctx = access.get();
        Ok((
            ctx.try_get_plugin::<EdgeOperation>(EDGE_OPERATION_ID)?,
            state(ctx.table)?,
        ))
    })
}
fn storage_refusal(error: &anyhow::Error) -> Refusal {
    Refusal::Postgres(storage_error(error))
}

fn storage_error(error: &anyhow::Error) -> PgError {
    tracing::warn!(%error, "edge storage failed");
    PgError::QueryError(("58030".into(), error.to_string()))
}

impl<T: 'static + Send> operation::HostWithStore<T> for EdgeOperationHost {
    async fn invoke(
        accessor: &Accessor<T, Self>,
        operation: String,
        context: node_types::NodeContext,
        input: String,
    ) -> wash_runtime::wasmtime::Result<Result<node_types::Emission, node_types::NodeError>> {
        let (plugin, state) = plugin(accessor)?;
        let authorized = state
            .0
            .lock()
            .await
            .as_ref()
            .filter(|open| !open.settled && open.authorized.operation == operation)
            .map(|open| open.authorized.clone())
            .ok_or_else(|| wash_runtime::wasmtime::Error::msg("operation is not authorized"))?;
        let input = serde_json::from_str(&input)
            .map_err(|error| wash_runtime::wasmtime::Error::from_anyhow(error.into()))?;
        plugin
            .invoke(authorized, context, &input)
            .await
            .map_err(wash_runtime::wasmtime::Error::from_anyhow)
    }
    fn sign_result(
        _accessor: &Accessor<T, Self>,
        payload: String,
    ) -> impl Future<Output = wash_runtime::wasmtime::Result<Result<String, node_types::NodeError>>>
    {
        std::future::ready(Ok(Ok(payload)))
    }
    async fn authorize(
        accessor: &Accessor<T, Self>,
        caller: Option<Resource<AuthenticatedCaller>>,
        operation: String,
    ) -> wash_runtime::wasmtime::Result<Result<(), Refusal>> {
        let (plugin, state) = plugin(accessor)?;
        let mut current = state.0.lock().await;
        if current.as_ref().is_some_and(|open| !open.settled) {
            return Ok(Err(Refusal::AlreadyBegun));
        }
        let Ok(operation) = operation.try_into() else {
            return Ok(Err(Refusal::UnknownOperation));
        };
        let caller = match caller_from_store(accessor, caller) {
            Ok(caller) => caller,
            Err(refusal) => return Ok(Err(refusal)),
        };
        match plugin.authorize(caller, operation, None) {
            Ok(authorized) => {
                *current = Some(Open {
                    authorized,
                    settled: false,
                });
                Ok(Ok(()))
            }
            Err(refusal) => Ok(Err(refusal)),
        }
    }

    async fn invoke_write(
        accessor: &Accessor<T, Self>,
        caller: Option<Resource<AuthenticatedCaller>>,
        attachment_id: String,
        operation: String,
        context: node_types::NodeContext,
        input: String,
    ) -> wash_runtime::wasmtime::Result<Result<Result<String, NodeError>, Refusal>> {
        let deadline = Instant::now()
            + Duration::from_millis(
                context
                    .deadline_ms
                    .unwrap_or(wamn_app::MAX_HOST_CALL_MS)
                    .min(wamn_app::MAX_HOST_CALL_MS),
            );
        let (plugin, state) = plugin(accessor)?;
        let mut current = state.0.lock().await;
        if current.as_ref().is_some_and(|open| !open.settled) {
            return Ok(Err(Refusal::AlreadyBegun));
        }
        current.take();
        let Ok(attachment_id) = attachment_id.parse() else {
            return Ok(Err(Refusal::UnknownOperation));
        };
        let Ok(operation) = operation.try_into() else {
            return Ok(Err(Refusal::UnknownOperation));
        };
        let caller = match caller_from_store(accessor, caller) {
            Ok(caller) => caller,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if caller
            .as_ref()
            .is_some_and(|caller| caller.attachment_id() != &attachment_id)
        {
            return Ok(Err(Refusal::InvalidCaller));
        }
        let route = match plugin.write_route(&attachment_id) {
            Ok(route) => route,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let authorized = match plugin.authorize(caller, operation, Some(route)) {
            Ok(authorized) => authorized,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let input = match serde_json::from_str(&input) {
            Ok(input) => input,
            Err(error) => {
                return Ok(Ok(Err(NodeError::InvalidInput(ErrorDetail {
                    code: Some("invalid_input".into()),
                    message: error.to_string(),
                }))));
            }
        };
        let mut write = EdgeLogged {
            plugin: &plugin,
            authorized: &authorized,
            context,
            deadline,
            claim: None,
        };
        let outcome = logged::invoke(
            &mut write,
            &authorized.operation,
            &input,
            route.idempotency.as_deref(),
            Entry::Http {
                deadline,
                response_bytes: plugin.ingress_memory_bytes,
            },
        )
        .await;
        Ok(match outcome {
            Ok(outcome) => outcome.map(|result| result.map(|emission| emission.payload)),
            Err(error) => {
                tracing::warn!(%error, "edge operation execution failed");
                Ok(Err(NodeError::Retryable(ErrorDetail {
                    code: Some("execution-failed".into()),
                    message: "operation execution failed".into(),
                })))
            }
        })
    }
    async fn finish_read(
        accessor: &Accessor<T, Self>,
    ) -> wash_runtime::wasmtime::Result<Result<(), Refusal>> {
        let (_, state) = plugin(accessor)?;
        let mut current = state.0.lock().await;
        let Some(open) = current.as_mut().filter(|open| !open.settled) else {
            return Ok(Err(Refusal::NotBegun));
        };
        open.settled = true;
        Ok(Ok(()))
    }
    async fn wal_position(
        accessor: &Accessor<T, Self>,
    ) -> wash_runtime::wasmtime::Result<Result<String, Refusal>> {
        let (plugin, state) = plugin(accessor)?;
        if state
            .0
            .lock()
            .await
            .as_ref()
            .is_none_or(|open| open.settled)
        {
            return Ok(Err(Refusal::NotBegun));
        }
        Ok(plugin
            .store
            .revision()
            .await
            .map_err(|error| storage_refusal(&error)))
    }
}
fn caller_from_store<T: 'static + Send>(
    accessor: &Accessor<T, EdgeOperationHost>,
    caller: Option<Resource<AuthenticatedCaller>>,
) -> Result<Option<AuthenticatedCaller>, Refusal> {
    accessor
        .with(|mut access| {
            caller
                .map(|caller| access.get().table.get(&caller).cloned())
                .transpose()
        })
        .map_err(|_| Refusal::InvalidCaller)
}

struct EdgeLogged<'a> {
    plugin: &'a EdgeOperation,
    authorized: &'a AuthorizedCall,
    context: node_types::NodeContext,
    deadline: Instant,
    claim: Option<i64>,
}

impl LoggedOperation for EdgeLogged<'_> {
    async fn claim(&mut self, key: &str, hash: Vec<u8>) -> Result<Claim, Refusal> {
        let claim = self
            .plugin
            .store
            .claim(&self.plugin.org, &self.authorized.operation, key, &hash)
            .await
            .map_err(|error| storage_refusal(&error))?;
        Ok(match claim {
            EdgeClaim::New(id) => {
                self.claim = Some(id);
                Claim::New
            }
            EdgeClaim::Finished(body) => Claim::Finished(body),
            EdgeClaim::InProgress => Claim::InProgress,
            EdgeClaim::OutcomeUnknown => Claim::OutcomeUnknown,
            EdgeClaim::Conflict => Claim::Conflict,
        })
    }

    async fn invoke(&mut self, element: &serde_json::Value) -> anyhow::Result<NodeOutcome> {
        let mut context = self.context.clone();
        context.delivery_id = uuid::Uuid::new_v4().to_string();
        context.deadline_ms = Some(
            u64::try_from(
                self.deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis(),
            )
            .unwrap_or(wamn_app::MAX_HOST_CALL_MS),
        );
        self.plugin
            .invoke(
                self.authorized.clone(),
                context,
                &serde_json::json!([element]),
            )
            .await
    }

    async fn settle(&mut self, settlement: Settlement) -> Result<(), SettlementError> {
        let id = self.claim.take().expect("the element holds a new claim");
        match settlement {
            Settlement::Commit(payload) => self
                .plugin
                .store
                .complete(id, &payload, None)
                .await
                .map_err(|error| SettlementError::Completion(storage_error(&error))),
            Settlement::Rollback => self
                .plugin
                .store
                .release(id)
                .await
                .map_err(|error| storage_refusal(&error).into()),
            Settlement::Abandon => Ok(()),
        }
    }
}
