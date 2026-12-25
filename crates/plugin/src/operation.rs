//! Entry-owned operations on the Store's host transaction.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use wamn_package::canonical_name::CanonicalName;
use wamn_package::registered_operation::RegisteredOperation;

use crate::blobstore::result_signing::SignedUrls;
use crate::invocation::{AuthorizedInvocation, InvocationRequest};
use anyhow::Context as _;
use wamn_app::app_config::{AppComponent, AppConfig, AppOperation, AppOperationType};
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{DeliveryClass, EXECUTION_FAILED, OperationRefusal};
use wamn_app::result_signing::{ResultSigning, ResultSigningError};
use wamn_connection::connection::{ConnectionInvocation, InvocationEntry};
use wamn_engine::entry_operation::operation::{self as wit, Refusal};
use wamn_engine::ingress::CallerResource;
use wamn_engine::invocation_trace::invocation_trace;
use wamn_engine::operation::logged::{
    self, Answer, Entry, LoggedOperation, NodeOutcome, Settlement, SettlementError,
};
use wamn_engine::operation::node_types::{ErrorDetail, NodeContext, NodeError};
use wamn_engine::operation::{OPERATION_ID, OperationBinding, WamnOperation};
use wamn_postgres::{DatabaseCause, DatabaseFault, SessionIdentity, SqlError};
use wash_runtime::engine::ctx::ActiveCtx;
use wash_runtime::wasmtime::component::{Accessor, HasData, Resource, ResourceTable};

use super::operation_sql::{Claim, ClaimRequest, CommitFailure};
use super::scope_registry;
use super::types::into_guest_error;
use super::write_log::WriteLogStore;
use super::{OperationHost, OperationTransaction, PgCommitFailure, WAMN_POSTGRES_ID};
use wamn_authentication::authorization::{SessionIdentityError, SessionIdentityErrorType};

/// Delivery counters shared by all operations of this PostgreSQL plugin.
#[derive(Debug)]
pub(super) struct OperationMetrics {
    attempts: opentelemetry::metrics::Counter<u64>,
    errors: opentelemetry::metrics::Counter<u64>,
}

impl Default for OperationMetrics {
    fn default() -> Self {
        let meter = opentelemetry::global::meter(OPERATION_ID);
        Self {
            attempts: meter.u64_counter("wamn.router.delivery.attempts").build(),
            errors: meter.u64_counter("wamn.router.delivery.errors").build(),
        }
    }
}

impl OperationMetrics {
    fn record(&self, source: &CanonicalName, class: DeliveryClass) {
        let mut attributes = vec![
            opentelemetry::KeyValue::new("wamn.source.type", "attachment"),
            opentelemetry::KeyValue::new("wamn.source.id", source.to_string()),
        ];
        self.attempts.add(1, &attributes);
        if let Some(error) = class.error() {
            attributes.push(opentelemetry::KeyValue::new("wamn.delivery.error", error));
            self.errors.add(1, &attributes);
        }
    }
}

/// Immutable authority installed by the host before a workload starts.
#[derive(Debug)]
pub(super) struct OperationWorkload {
    pub(super) workload: Box<str>,
    identity: SessionIdentity,
    app: Arc<AppConfig>,
    context: Option<Arc<wamn_connection::invocation::ReleaseContext>>,
    operations: BTreeMap<CanonicalName, (usize, Option<RegisteredOperation>)>,
}

impl OperationHost {
    pub(super) fn bind_entry_instance(
        &self,
        workload: &str,
        component: &str,
        config: Arc<AppConfig>,
    ) -> anyhow::Result<()> {
        self.authorization.bind_app(workload, &config)?;
        let context = if config.has_component_connections() {
            Some(Arc::new(wamn_connection::invocation::ReleaseContext::new(
                Arc::clone(&config),
                Arc::clone(&self.authorization).facts(Arc::clone(&config))?,
            )?))
        } else {
            None
        };
        let identity = SessionIdentity {
            project_env_key: Some(wamn_registry::name::project_env_key(
                &config.org,
                &config.project,
                &config.env,
            )),
            project: Some(config.project.clone()),
            app: Some(config.app.clone()),
            ..SessionIdentity::default()
        };
        let operations = config
            .components
            .iter()
            .enumerate()
            .flat_map(|(index, component)| {
                component
                    .operations
                    .iter()
                    .filter(|(_, operation)| operation.handler.is_none())
                    .map(move |(name, operation)| {
                        let grant = operation
                            .public
                            .then(|| name.as_str().parse())
                            .transpose()?;
                        Ok((name.clone(), (index, grant)))
                    })
            })
            .collect::<anyhow::Result<_>>()?;
        self.operation_workloads
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                component.to_owned(),
                Arc::new(OperationWorkload {
                    workload: workload.into(),
                    identity,
                    app: config,
                    context,
                    operations,
                }),
            );
        Ok(())
    }
}

/// Keep the selected targets while an admitted request waits for SQL.
struct StoreOperation {
    binding: tokio::sync::OwnedRwLockReadGuard<OperationBinding>,
    workload: Arc<str>,
    open: tokio::sync::Mutex<Option<OpenOperation>>,
}

impl StoreOperation {
    fn new(invoker: &WamnOperation, workload: &Arc<str>) -> Option<Self> {
        Some(Self {
            binding: invoker.binding(workload)?,
            workload: Arc::clone(workload),
            open: tokio::sync::Mutex::default(),
        })
    }
}

#[derive(Debug)]
struct OpenOperation {
    postgres: Arc<OperationHost>,
    authority: Arc<AuthorizedInvocation>,
    operation: CanonicalName,
    key: String,
    source: Option<CanonicalName>,
    settled: bool,
    signed_result: Option<SigningAuthority>,
}

#[derive(Debug)]
struct SigningAuthority {
    workload: Arc<OperationWorkload>,
    deadline: tokio::time::Instant,
}

impl OpenOperation {
    fn scope(&self) -> &str {
        self.authority.id()
    }
    fn transaction(&self) -> Option<OperationTransaction> {
        scope_registry::operation_transaction_for(&self.postgres.scopes, self.scope())
    }
    fn end_execution(&self) {
        let transaction = self
            .postgres
            .scopes
            .update_existing::<crate::scope_registry::Authority, _>(self.scope(), |record| {
                record.identity = SessionIdentity::default();
                record.app = None;
                record.workflow_run = None;
                record.depth = 0;
                record.read = false;
                record.transaction.take()
            });
        drop(transaction);
    }

    fn record(&self, class: DeliveryClass) {
        if let Some(source) = &self.source {
            self.postgres.operation_metrics.record(source, class);
        }
    }

    fn store(&self) -> WriteLogStore {
        let identity = scope_registry::session_identity(&self.postgres.scopes, self.scope())
            .expect("active invocation identity");
        WriteLogStore::new(
            &self.postgres,
            identity
                .project
                .unwrap_or_else(|| super::DEFAULT_PROJECT.to_owned()),
            identity
                .project_env_key
                .expect("active invocation has a project environment"),
        )
    }
}

impl Drop for OpenOperation {
    fn drop(&mut self) {
        if !self.settled {
            self.record(DeliveryClass::ExecutionFailed);
        }
    }
}

fn state(table: &mut ResourceTable) -> Option<Arc<StoreOperation>> {
    table
        .iter_mut()
        .find_map(|entry| entry.downcast_ref::<Arc<StoreOperation>>().map(Arc::clone))
}

/// Context for failures below the WIT boundary.
#[derive(Debug)]
struct OperationError {
    type_: OperationErrorType,
    scope: String,
    source: SessionIdentityError,
}

#[derive(Debug)]
enum OperationErrorType {
    Identity,
    Transaction,
}

impl std::fmt::Display for OperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "bind {:?} for {}: {}",
            self.type_, self.scope, self.source
        )
    }
}

impl std::error::Error for OperationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn binding_error(type_: OperationErrorType, scope: &str, source: anyhow::Error) -> Refusal {
    // Principal reads classify their failures. The other binding steps only
    // validate identity and install local authority.
    let source = source
        .downcast::<SessionIdentityError>()
        .unwrap_or_else(|source| SessionIdentityError {
            type_: SessionIdentityErrorType::Authorization,
            context: "bind operation authority",
            source: Arc::new(source),
        });
    let error = OperationError {
        type_,
        scope: scope.to_owned(),
        source,
    };
    tracing::warn!(category = ?error.source.type_, error = %error, "operation binding refused");
    Refusal::Postgres(match error.source.type_ {
        SessionIdentityErrorType::Authorization => super::PgError::PermissionDenied,
        SessionIdentityErrorType::Infrastructure => super::PgError::ConnectionUnavailable,
    })
}

/// The `wamn:operation` host over PostgreSQL. It reaches the Store's state
/// through [`ActiveCtx`], as the other `wamn:postgres` imports do.
pub(super) struct PostgresOperation;

impl HasData for PostgresOperation {
    type Data<'a> = ActiveCtx<'a>;
}

impl<T: 'static + Send> wit::HostWithStore<T> for PostgresOperation {
    async fn invoke(
        accessor: &Accessor<T, Self>,
        operation: String,
        context: wamn_engine::operation::node_types::NodeContext,
        input: String,
    ) -> wash_runtime::wasmtime::Result<
        Result<
            wamn_engine::operation::node_types::Emission,
            wamn_engine::operation::node_types::NodeError,
        >,
    > {
        let operation: CanonicalName = operation
            .try_into()
            .map_err(wash_runtime::wasmtime::Error::new)?;
        let store = accessor
            .with(|mut access| state(access.get().table))
            .ok_or_else(|| wash_runtime::wasmtime::Error::msg("operation is not authorized"))?;
        let authority = {
            let current = store.open.lock().await;
            let open = current
                .as_ref()
                .filter(|open| !open.settled && open.operation == operation)
                .ok_or_else(|| wash_runtime::wasmtime::Error::msg("operation authority differs"))?;
            Arc::clone(&open.authority)
        };
        let (postgres, trace) = accessor.with(|mut access| {
            let mut ctx = access.get();
            Ok::<_, wash_runtime::wasmtime::Error>((
                ctx.try_get_plugin::<OperationHost>(WAMN_POSTGRES_ID)?,
                invocation_trace(&mut ctx),
            ))
        })?;
        trace
            .run(store.binding.invoke(
                &postgres.scopes,
                Arc::from(authority.id()),
                operation,
                context,
                input,
            ))
            .await
            .map_err(wash_runtime::wasmtime::Error::from_anyhow)
    }

    async fn sign_result(
        accessor: &Accessor<T, Self>,
        payload: String,
    ) -> wash_runtime::wasmtime::Result<Result<String, wamn_engine::operation::node_types::NodeError>>
    {
        let store = accessor
            .with(|mut access| state(access.get().table))
            .ok_or_else(|| wash_runtime::wasmtime::Error::msg("operation is not authorized"))?;
        let current = store.open.lock().await;
        let current = current
            .as_ref()
            .ok_or_else(|| wash_runtime::wasmtime::Error::msg("operation is not authorized"))?;
        let Some(signing) = current.signed_result.as_ref() else {
            return Ok(Ok(payload));
        };
        let request = ResultSigning {
            workload: &signing.workload.workload,
            operation: &current.operation,
            caller: current.authority.caller.as_ref(),
            reads: signing
                .workload
                .app
                .components
                .iter()
                .find_map(|component| component.operations.get(&current.operation))
                .and_then(|operation| operation.signed_result.as_ref())
                .expect("admitted signed operation retains its result facts"),
            payload,
            response_bytes: current.postgres.ingress_memory_bytes,
            deadline: current
                .postgres
                .scopes
                .execution(current.scope())
                .map_or(signing.deadline, |execution| execution.deadline())
                .into_std(),
        };
        let trace = accessor.with(|mut access| invocation_trace(&mut access.get()));
        Ok(trace
            .run(
                current
                    .postgres
                    .sign_result(request, &mut SignedUrls::new()),
            )
            .await
            .map_err(Into::into))
    }

    async fn finish_read(
        accessor: &Accessor<T, Self>,
    ) -> wash_runtime::wasmtime::Result<Result<(), Refusal>> {
        let Some(store) = accessor.with(|mut access| state(access.get().table)) else {
            return Ok(Err(Refusal::NotBegun));
        };
        let mut current = store.open.lock().await;
        if current.as_ref().is_none_or(|open| open.settled) {
            return Ok(Err(Refusal::NotBegun));
        }
        let mut open = current.take().expect("authorized read exists");
        let trace = accessor.with(|mut access| invocation_trace(&mut access.get()));
        if let Some(transaction) = open.transaction()
            && let Err(failure) = trace
                .run(transaction.commit(open.postgres.scopes.execution(open.scope())))
                .await
        {
            return Ok(Err(match failure {
                PgCommitFailure::RolledBack(error) => Refusal::Postgres(error),
                PgCommitFailure::Uncertain(_) => Refusal::OutcomeUnknown,
            }));
        }
        open.record(DeliveryClass::Delivered);
        open.settled = true;
        open.end_execution();
        *current = Some(open);
        Ok(Ok(()))
    }

    async fn wal_position(
        accessor: &Accessor<T, Self>,
    ) -> wash_runtime::wasmtime::Result<Result<String, Refusal>> {
        let Some(store) = accessor.with(|mut access| state(access.get().table)) else {
            return Ok(Err(Refusal::NotBegun));
        };
        let current = store.open.lock().await;
        let Some(open) = current.as_ref() else {
            return Ok(Err(Refusal::NotBegun));
        };
        if open.settled {
            return Ok(Err(Refusal::NotBegun));
        }
        let Some(transaction) = open.transaction() else {
            return Ok(Err(Refusal::NotBegun));
        };
        let trace = accessor.with(|mut access| invocation_trace(&mut access.get()));
        Ok(trace
            .run(transaction.wal_position())
            .await
            .map_err(Refusal::Postgres))
    }

    async fn authorize(
        accessor: &Accessor<T, Self>,
        caller: Option<Resource<CallerResource>>,
        operation: String,
    ) -> wash_runtime::wasmtime::Result<Result<(), Refusal>> {
        let (store, postgres, caller) = match entry_state(accessor, caller)? {
            Ok(entry) => entry,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let Ok(operation) = CanonicalName::try_from(operation) else {
            return Ok(Err(Refusal::UnknownOperation));
        };
        let mut current = store.open.lock().await;
        if current.as_ref().is_some_and(|open| !open.settled) {
            return Ok(Err(Refusal::AlreadyBegun));
        }
        current.take();
        let trace = accessor.with(|mut access| {
            let mut ctx = access.get();
            ctx.component_id = Arc::clone(&store.workload);
            invocation_trace(&mut ctx)
        });
        let result = trace
            .run(authorize_http_read(
                &postgres,
                &store.workload,
                caller.as_ref(),
                &operation,
            ))
            .await;
        match result {
            Ok(open) => {
                accessor.with(|mut access| access.get().component_id = Arc::from(open.scope()));
                *current = Some(open);
                Ok(Ok(()))
            }
            Err(refusal) => {
                record_refusal(&postgres, caller.as_ref(), &operation, &refusal);
                Ok(Err(refusal))
            }
        }
    }

    async fn invoke_write(
        accessor: &Accessor<T, Self>,
        caller: Option<Resource<CallerResource>>,
        attachment_id: String,
        operation: String,
        context: NodeContext,
        input: String,
    ) -> wash_runtime::wasmtime::Result<Result<Result<String, NodeError>, Refusal>> {
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_millis(
                context
                    .deadline_ms
                    .unwrap_or(wamn_app::MAX_HOST_CALL_MS)
                    .min(wamn_app::MAX_HOST_CALL_MS),
            );
        let (store, postgres, caller) = match entry_state(accessor, caller)? {
            Ok(entry) => entry,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let Ok(attachment_id) = CanonicalName::try_from(attachment_id) else {
            return Ok(Err(Refusal::UnknownOperation));
        };
        if caller
            .as_ref()
            .is_some_and(|caller| caller.attachment_id() != &attachment_id)
        {
            return Ok(Err(Refusal::InvalidCaller));
        }
        let Some(routes) = postgres.scopes.routes(&store.workload) else {
            return Ok(Err(Refusal::UnknownOperation));
        };
        let Some(route) = routes.definition(&attachment_id) else {
            return Ok(Err(Refusal::UnknownOperation));
        };
        if route.sealed_operation_id != operation {
            return Ok(Err(Refusal::UnknownOperation));
        }
        let Ok(operation) = route.sealed_operation_id.parse::<CanonicalName>() else {
            return Ok(Err(Refusal::UnknownOperation));
        };
        drop(routes);
        let mut current = store.open.lock().await;
        if current.as_ref().is_some_and(|open| !open.settled) {
            return Ok(Err(Refusal::AlreadyBegun));
        }
        current.take();
        let trace = accessor.with(|mut access| {
            let mut ctx = access.get();
            ctx.component_id = Arc::clone(&store.workload);
            invocation_trace(&mut ctx)
        });
        let outcome = trace
            .run(invoke_http_write(
                &postgres,
                &store.workload,
                caller.as_ref(),
                &operation,
                &store.binding,
                HttpWrite {
                    context,
                    input,
                    deadline,
                },
            ))
            .await;
        Ok(outcome)
    }
}

type EntryState = (
    Arc<StoreOperation>,
    Arc<OperationHost>,
    Option<AuthenticatedCaller>,
);

fn entry_state<T: 'static + Send>(
    accessor: &Accessor<T, PostgresOperation>,
    caller: Option<Resource<CallerResource>>,
) -> wash_runtime::wasmtime::Result<Result<EntryState, Refusal>> {
    accessor.with(|mut access| {
        let ctx = access.get();
        let Ok(caller) = caller
            .map(|caller| {
                ctx.table
                    .get(&caller)
                    .map(|resource| resource.caller.clone())
            })
            .transpose()
        else {
            return Ok(Err(Refusal::InvalidCaller));
        };
        let store = if let Some(store) = state(ctx.table) {
            store
        } else {
            let invoker = ctx.try_get_plugin::<WamnOperation>(OPERATION_ID)?;
            let Some(store) = StoreOperation::new(&invoker, &ctx.component_id) else {
                return Ok(Err(Refusal::UnknownOperation));
            };
            let store = Arc::new(store);
            ctx.table.push(Arc::clone(&store))?;
            store
        };
        let postgres = ctx.try_get_plugin::<OperationHost>(WAMN_POSTGRES_ID)?;
        Ok(Ok((store, postgres, caller)))
    })
}

fn record_refusal(
    postgres: &OperationHost,
    caller: Option<&AuthenticatedCaller>,
    operation: &CanonicalName,
    refusal: &Refusal,
) {
    let source = caller.map_or(operation, AuthenticatedCaller::attachment_id);
    postgres.operation_metrics.record(
        source,
        match refusal {
            Refusal::GrantDenied | Refusal::InvalidCaller => DeliveryClass::PermissionDenied,
            _ => DeliveryClass::ExecutionFailed,
        },
    );
}

struct HttpWrite {
    context: NodeContext,
    input: String,
    deadline: tokio::time::Instant,
}

async fn invoke_http_write(
    postgres: &Arc<OperationHost>,
    workload: &str,
    caller: Option<&AuthenticatedCaller>,
    operation: &CanonicalName,
    binding: &OperationBinding,
    HttpWrite {
        context,
        input,
        deadline,
    }: HttpWrite,
) -> Result<Result<String, NodeError>, Refusal> {
    let (first, facts) = authorize_entry(postgres, workload, caller, operation, true)
        .inspect_err(|refusal| record_refusal(postgres, caller, operation, refusal))?;
    let (component, _) = &facts.operations[operation];
    let policy = &facts.app.components[*component].operations[operation];
    let mut first = Some(first);
    let prepare = |key: &str| {
        let mut open = match first.take() {
            Some(open) => open,
            None => authorize_entry(postgres, workload, caller, operation, true)?.0,
        };
        key.clone_into(&mut open.key);
        Ok(open)
    };
    let input: serde_json::Value = match serde_json::from_str(&input) {
        Ok(input) => input,
        Err(error) => {
            return Ok(Err(NodeError::InvalidInput(ErrorDetail {
                code: Some("invalid_input".into()),
                message: error.to_string(),
            })));
        }
    };
    if let Some(elements) = input.as_array()
        && let Some(ms) = postgres.capture_batch_retry_ms(&facts.app.project, elements.len())
    {
        return Ok(Err(NodeError::RateLimited(
            wamn_engine::operation::node_types::RateLimitDetail {
                detail: ErrorDetail {
                    code: Some("retry".into()),
                    message: "capture is behind".into(),
                },
                retry_after_ms: Some(ms),
            },
        )));
    }
    let invoke = |scope: Arc<str>, input| {
        let delivery = postgres
            .scopes
            .read::<scope_registry::Authority, _>(&scope, |record| record.workflow_run.clone())
            .flatten()
            .unwrap_or_default();
        let mut context = context.clone();
        context.delivery_id = delivery;
        context.deadline_ms = Some(
            u64::try_from(
                deadline
                    .saturating_duration_since(tokio::time::Instant::now())
                    .as_millis(),
            )
            .unwrap_or(wamn_app::MAX_HOST_CALL_MS),
        );
        binding.invoke(&postgres.scopes, scope, operation.clone(), context, input)
    };
    let result = OperationHost::invoke_logged_node(
        operation,
        policy,
        &input,
        prepare,
        invoke,
        Entry::Http {
            deadline,
            response_bytes: postgres.ingress_memory_bytes,
        },
        WriteSigning {
            workload: &facts.workload,
            deadline,
        },
    )
    .await;
    match result {
        Ok(result) => result.map(|outcome| outcome.map(|emission| emission.payload)),
        Err(error) => {
            tracing::warn!(%error, %operation, "operation execution failed");
            Ok(Err(NodeError::Retryable(ErrorDetail {
                code: Some(EXECUTION_FAILED.into()),
                message: "operation execution failed".into(),
            })))
        }
    }
}

async fn authorize_http_read(
    postgres: &Arc<OperationHost>,
    workload: &str,
    caller: Option<&AuthenticatedCaller>,
    operation: &CanonicalName,
) -> Result<OpenOperation, Refusal> {
    let (mut open, _) = authorize_entry(postgres, workload, caller, operation, false)?;
    let transaction = postgres
        .begin_operation_transaction(open.scope())
        .await
        .map_err(Refusal::Postgres)?;
    scope_registry::bind_operation_transaction(&postgres.scopes, open.scope(), &transaction)
        .map_err(|error| binding_error(OperationErrorType::Transaction, open.scope(), error))?;
    open.settled = false;
    Ok(open)
}

fn authorize_entry(
    postgres: &Arc<OperationHost>,
    workload: &str,
    caller: Option<&AuthenticatedCaller>,
    operation: &CanonicalName,
    write: bool,
) -> Result<(OpenOperation, Arc<OperationWorkload>), Refusal> {
    let facts = postgres
        .operation_workloads
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(workload)
        .cloned()
        .ok_or(Refusal::UnknownOperation)?;
    let (component_index, grant) = facts
        .operations
        .get(operation)
        .ok_or(Refusal::UnknownOperation)?;
    let component = &facts.app.components[*component_index];
    let policy = &component.operations[operation];
    let read = policy.type_ == Some(AppOperationType::Read);
    if read && write {
        return Err(Refusal::ReadsClaimNothing);
    }
    if !write
        && matches!(
            policy.type_,
            Some(AppOperationType::Write | AppOperationType::Delete)
        )
    {
        return Err(Refusal::GrantDenied);
    }
    // A caller handle belongs to a configured route of this workload.
    if let Some(caller) = caller
        && postgres
            .scopes
            .routes(workload)
            .is_none_or(|routes| routes.route(caller.attachment_id()).is_none())
    {
        return Err(Refusal::InvalidCaller);
    }
    let delivery = uuid::Uuid::new_v4().to_string();
    let source = caller.map_or_else(
        || operation.clone(),
        |caller| caller.attachment_id().to_owned(),
    );
    let identity = SessionIdentity {
        schema: component
            .schema
            .clone()
            .or_else(|| facts.identity.schema.clone()),
        written_join_order: component.written_join_order,
        user_id: caller.map(|caller| caller.principal_id().to_owned()),
        role: caller
            .and_then(AuthenticatedCaller::active_role)
            .map(String::from),
        operation: Some(operation.clone()),
        ..facts.identity.clone()
    };
    let authority = AuthorizedInvocation::enter(
        &postgres.scopes,
        InvocationRequest {
            context: facts.context.as_ref().map(Arc::clone),
            scope: wamn_engine::operation::next_scope(workload).into_string(),
            identity,
            app: Some(Arc::clone(&facts.app)),
            caller: caller.cloned(),
            registered_operation: grant.as_ref(),
            workflow_run: Some(delivery),
            depth: 0,
            invocation: Some(
                wamn_connection::connection::ConnectionInvocation::for_operation(
                    &facts.app, operation,
                )
                .map_err(|error| binding_error(OperationErrorType::Identity, workload, error))?,
            ),
            read,
        },
    )
    .map_err(|error| {
        if error.downcast_ref::<OperationRefusal>().is_some() {
            Refusal::GrantDenied
        } else {
            binding_error(OperationErrorType::Identity, workload, error)
        }
    })?;
    let open = OpenOperation {
        postgres: Arc::clone(postgres),
        authority,
        operation: operation.clone(),
        key: String::new(),
        source: Some(source),
        settled: true,
        signed_result: (!write
            && policy
                .signed_result
                .as_ref()
                .is_some_and(|result| !result.fields.is_empty()))
        .then(|| SigningAuthority {
            workload: Arc::clone(&facts),
            deadline: tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION,
        }),
    };
    Ok((open, facts))
}

async fn claim_operation(
    open: &OpenOperation,
    transacted: bool,
    delete: bool,
    request: Vec<u8>,
) -> Result<Claim, Refusal> {
    Ok(if transacted {
        let request = ClaimRequest {
            operation: &open.operation,
            key: &open.key,
            bytes: &request,
        };
        let known_result = delete.then(|| super::write_log::DELETED_RESULT.to_owned());
        let (transaction, claim) = open
            .postgres
            .begin_claimed_transaction(open.scope(), request, known_result, &mut false)
            .await
            .map_err(|error| Refusal::Postgres(into_guest_error(error)))?;
        if matches!(claim, Claim::New) {
            scope_registry::bind_operation_transaction(
                &open.postgres.scopes,
                open.scope(),
                &transaction,
            )
            .map_err(|error| binding_error(OperationErrorType::Transaction, open.scope(), error))?;
        } else {
            transaction.rollback().await.map_err(Refusal::Postgres)?;
        }
        claim
    } else {
        open.store()
            .claim(&open.operation, &open.key, request)
            .await
            .map_err(Refusal::Postgres)?
    })
}

async fn complete_operation(open: &OpenOperation, result: String) -> Result<(), SettlementError> {
    if let Some(transaction) = open.transaction() {
        transaction.finish_opaque(&open.operation, &open.key, result);
        transaction
            .commit(open.postgres.scopes.execution(open.scope()))
            .await
            .map_err(|error| match error {
                PgCommitFailure::RolledBack(error) => SettlementError::RolledBack(error),
                PgCommitFailure::Uncertain(_) => Refusal::OutcomeUnknown.into(),
            })
    } else {
        open.store()
            .complete(&open.operation, &open.key, result)
            .await
            .map_err(SettlementError::Completion)
    }
}

struct WriteSigning<'a> {
    workload: &'a str,
    deadline: tokio::time::Instant,
}

struct PostgresLogged<'a, Prepare, Invoke> {
    policy: &'a AppOperation,
    prepare: Prepare,
    invoke: Invoke,
    open: Option<OpenOperation>,
    signing: Option<WriteSigning<'a>>,
    signing_invocations: VecDeque<OpenOperation>,
    entry: Entry,
    urls: SignedUrls,
}

impl<Prepare, Invoke, Fut> LoggedOperation for PostgresLogged<'_, Prepare, Invoke>
where
    Prepare: FnMut(&str) -> Result<OpenOperation, Refusal> + Send,
    Invoke: FnMut(Arc<str>, String) -> Fut + Send,
    Fut: Future<Output = anyhow::Result<NodeOutcome>> + Send,
{
    fn envelope_maximum(&self) -> Option<u32> {
        Some(
            self.policy
                .envelope_maximum
                .unwrap_or(wamn_package::manifest::ENVELOPE.maximum),
        )
    }

    async fn claim(&mut self, key: &str, hash: Vec<u8>) -> Result<Claim, Refusal> {
        self.open.take();
        let mut open = (self.prepare)(key)?;
        let claim = claim_operation(
            &open,
            self.policy.host_transaction,
            self.policy.type_ == Some(AppOperationType::Delete),
            hash,
        )
        .await;
        match &claim {
            Ok(Claim::New) => {
                open.settled = false;
                self.open = Some(open);
            }
            Ok(Claim::Finished(_)) if self.signing.is_some() => {
                open.record(DeliveryClass::Delivered);
                if open.source.is_some() {
                    open.end_execution();
                }
                self.open = Some(open);
            }
            Ok(_) => open.record(DeliveryClass::Delivered),
            Err(_) => open.record(DeliveryClass::ExecutionFailed),
        }
        claim
    }

    async fn invoke(&mut self, element: &serde_json::Value) -> anyhow::Result<NodeOutcome> {
        let open = self.open.as_ref().expect("the element holds a new claim");
        (self.invoke)(Arc::from(open.scope()), serde_json::to_string(&[element])?).await
    }

    async fn settle(&mut self, settlement: Settlement) -> Result<(), SettlementError> {
        let mut open = self.open.take().expect("the element holds a new claim");
        // Workflow elements share one invocation scope.
        let unknown = open
            .postgres
            .scopes
            .update_existing::<scope_registry::Authority, _>(open.scope(), |record| {
                std::mem::take(&mut record.outcome_unknown)
            })
            .unwrap_or_default();
        let abandoned = matches!(settlement, Settlement::Abandon);
        let committed = matches!(settlement, Settlement::Commit(_));
        let result = match settlement {
            Settlement::Commit(result) => complete_operation(&open, result).await,
            Settlement::Rollback | Settlement::Abandon => match open.transaction() {
                Some(transaction) => transaction
                    .rollback()
                    .await
                    .map_err(|error| Refusal::Postgres(error).into()),
                None if abandoned => Ok(()),
                None if unknown => Err(Refusal::OutcomeUnknown.into()),
                None => open
                    .store()
                    .release_claim(&open.operation, &open.key)
                    .await
                    .map_err(|error| Refusal::Postgres(error).into()),
            },
        };
        if result.is_ok() && !abandoned {
            open.record(DeliveryClass::Delivered);
            open.settled = true;
        }
        let retain = result.is_ok() && committed && self.signing.is_some();
        if retain && open.source.is_some() {
            open.end_execution();
        } else {
            scope_registry::revoke_operation_transaction(&open.postgres.scopes, open.scope());
        }
        if retain {
            self.open = Some(open);
        }
        result
    }

    fn queue_signing(&mut self) -> bool {
        if self.signing.is_none() {
            return false;
        }
        let open = self
            .open
            .take()
            .expect("the element retains its signing authority");
        self.signing_invocations.push_back(open);
        true
    }

    async fn sign_answer(
        &mut self,
        answer: Answer,
        response_bytes: usize,
    ) -> Result<Answer, ResultSigningError> {
        let Some(signing) = &self.signing else {
            return Ok(answer);
        };
        let open = self
            .signing_invocations
            .pop_front()
            .expect("each signing answer retains its authority");
        let Some(reads) = self
            .policy
            .signed_result
            .as_ref()
            .filter(|reads| !reads.fields.is_empty())
        else {
            return Ok(answer);
        };
        let signing_failed = || ResultSigningError {
            code: Some("result_signing_failed".into()),
            message: "file result signing failed".into(),
        };
        // logged::sign_answers reserves the other answers and separators
        // against usize::MAX for workflows. Apply that reservation to the host limit.
        let response_bytes = match self.entry {
            Entry::Http { .. } => response_bytes,
            Entry::Workflow => open
                .postgres
                .ingress_memory_bytes
                .saturating_sub(usize::MAX - response_bytes),
        };
        let payload = open
            .postgres
            .sign_result(
                ResultSigning {
                    workload: signing.workload,
                    operation: &open.operation,
                    caller: open.authority.caller.as_ref(),
                    reads,
                    payload: logged::encode_result(&[answer], response_bytes)?,
                    response_bytes,
                    deadline: signing.deadline.into_std(),
                },
                &mut self.urls,
            )
            .await?;
        if payload.len() > response_bytes {
            return Err(logged::response_too_large());
        }
        let [answer] = serde_json::from_str(&payload).map_err(|_| signing_failed())?;
        Ok(answer)
    }
}

impl OperationHost {
    async fn invoke_logged_node<Prepare, Invoke, Fut>(
        operation: &CanonicalName,
        policy: &AppOperation,
        input: &serde_json::Value,
        prepare: Prepare,
        invoke: Invoke,
        entry: Entry,
        signing: WriteSigning<'_>,
    ) -> anyhow::Result<Result<NodeOutcome, Refusal>>
    where
        Prepare: FnMut(&str) -> Result<OpenOperation, Refusal> + Send,
        Invoke: FnMut(Arc<str>, String) -> Fut + Send,
        Fut: Future<Output = anyhow::Result<NodeOutcome>> + Send,
    {
        let signing = policy
            .signed_result
            .as_ref()
            .is_some_and(|reads| !reads.fields.is_empty())
            .then_some(signing);
        logged::invoke(
            &mut PostgresLogged {
                policy,
                prepare,
                invoke,
                open: None,
                signing,
                signing_invocations: VecDeque::new(),
                entry,
                urls: SignedUrls::new(),
            },
            operation,
            input,
            policy.idempotency_key.as_deref(),
            entry,
        )
        .await
    }
}

struct SiblingAuthority<'a> {
    caller: AuthenticatedCaller,
    entry: InvocationEntry,
    operation: &'a CanonicalName,
    grant: Option<&'a RegisteredOperation>,
    workflow_run: Option<String>,
    depth: u32,
    read: bool,
}

impl OperationWorkload {
    fn enter_sibling(
        &self,
        postgres: &OperationHost,
        ingress: &str,
        component: &AppComponent,
        request: SiblingAuthority<'_>,
    ) -> anyhow::Result<Arc<AuthorizedInvocation>> {
        let identity = SessionIdentity {
            schema: component.schema.clone(),
            written_join_order: component.written_join_order,
            user_id: Some(*request.caller.principal_id()),
            role: request.caller.active_role().map(String::from),
            operation: Some(request.operation.clone()),
            ..self.identity.clone()
        };
        AuthorizedInvocation::enter(
            &postgres.scopes,
            InvocationRequest {
                scope: wamn_engine::operation::next_scope(ingress).into_string(),
                identity,
                app: Some(Arc::clone(&self.app)),
                caller: Some(request.caller),
                context: self.context.as_ref().map(Arc::clone),
                registered_operation: request.grant,
                workflow_run: request.workflow_run,
                depth: request.depth,
                invocation: Some(ConnectionInvocation {
                    entry: request.entry,
                    package_id: component.package.clone(),
                    component_digest: component.digest,
                    component: component.name.parse()?,
                    operation: request.operation.clone(),
                }),
                read: request.read,
            },
        )
    }
}

/// The exact component and execution authority of one workflow node.
#[derive(Debug)]
pub struct WorkflowNode<'a> {
    pub route: &'a str,
    pub sibling: &'a str,
    pub operation: &'a CanonicalName,
    pub caller: AuthenticatedCaller,
    pub position: wamn_connection::connection::GraphPosition,
    pub workflow_run: Option<String>,
    pub depth: u32,
}

impl OperationHost {
    /// Share the application document already read from the route sibling.
    pub fn workflow_app(&self, route: &str) -> Option<Arc<AppConfig>> {
        self.operation_workloads
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(route)
            .map(|workload| Arc::clone(&workload.app))
    }

    fn sibling_workload(&self, ingress: &str) -> anyhow::Result<Arc<OperationWorkload>> {
        self.operation_workloads
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(ingress)
            .map(Arc::clone)
            .context("ingress has no SQL authority")
    }

    async fn sibling_transaction(
        &self,
        authority: &AuthorizedInvocation,
        enabled: bool,
    ) -> anyhow::Result<Option<OperationTransaction>> {
        if !enabled {
            return Ok(None);
        }
        let transaction = self.begin_operation_transaction(authority.id()).await?;
        scope_registry::bind_operation_transaction(&self.scopes, authority.id(), &transaction)?;
        Ok(Some(transaction))
    }

    /// Dispatch the exact sibling under the workflow's authority and operation policy.
    pub async fn dispatch_workflow_node<Fut>(
        self: &Arc<Self>,
        node: WorkflowNode<'_>,
        input: String,
        deadline: tokio::time::Instant,
        mut invoke: impl FnMut(&str, String) -> Fut + Send,
    ) -> anyhow::Result<NodeOutcome>
    where
        Fut: Future<Output = anyhow::Result<NodeOutcome>> + Send,
    {
        let facts = self.sibling_workload(node.route)?;
        let (component, operation) =
            wamn_app::app_config::workflow_call(&facts.app, node.sibling, node.operation)
                .context("workflow export is unknown on this sibling")?;
        let grant = operation
            .public
            .then(|| node.operation.as_str().parse())
            .transpose()?;
        let authority = facts.enter_sibling(
            self,
            node.route,
            component,
            SiblingAuthority {
                caller: node.caller,
                entry: InvocationEntry::Graph(node.position),
                operation: node.operation,
                grant: grant.as_ref(),
                workflow_run: node.workflow_run,
                depth: node.depth,
                read: operation.type_ == Some(AppOperationType::Read),
            },
        )?;
        let write = matches!(
            operation.type_,
            Some(AppOperationType::Write | AppOperationType::Delete)
        );
        let mut outcome = if write {
            let input = match serde_json::from_str(&input) {
                Ok(input) => input,
                Err(error) => {
                    return Ok(Err(NodeError::InvalidInput(ErrorDetail {
                        code: Some("invalid_input".into()),
                        message: error.to_string(),
                    })));
                }
            };
            let prepare = |key: &str| {
                Ok(OpenOperation {
                    postgres: Arc::clone(self),
                    authority: Arc::clone(&authority),
                    operation: node.operation.clone(),
                    key: key.to_owned(),
                    source: None,
                    settled: true,
                    signed_result: None,
                })
            };
            Self::invoke_logged_node(
                node.operation,
                operation,
                &input,
                prepare,
                |scope, input| invoke(&scope, input),
                Entry::Workflow,
                WriteSigning {
                    workload: &facts.workload,
                    deadline,
                },
            )
            .await?
            .map_err(|error| anyhow::anyhow!("operation write refused: {error:?}"))?
        } else {
            let transaction = self
                .sibling_transaction(
                    &authority,
                    operation.host_transaction || operation.type_ == Some(AppOperationType::Read),
                )
                .await?;
            let outcome = invoke(authority.id(), input).await?;
            if let Ok(emission) = &outcome {
                serde_json::from_str::<serde::de::IgnoredAny>(&emission.payload)
                    .context("workflow node emitted invalid JSON")?;
            }
            if let Some(transaction) = transaction {
                if outcome.is_ok() {
                    if let Err(error) = transaction
                        .commit(self.scopes.execution(authority.id()))
                        .await
                    {
                        let message = error.to_string();
                        return Ok(Err(match error {
                            PgCommitFailure::RolledBack(_) => NodeError::Retryable(ErrorDetail {
                                code: Some("rolled-back".into()),
                                message,
                            }),
                            PgCommitFailure::Uncertain(_) => NodeError::Terminal(ErrorDetail {
                                code: Some("outcome-unknown".into()),
                                message,
                            }),
                        }));
                    }
                } else {
                    transaction.rollback().await?;
                }
                scope_registry::revoke_operation_transaction(&self.scopes, authority.id());
            }
            outcome
        };
        if !write
            && let Ok(emission) = &mut outcome
            && let Some(reads) = &operation.signed_result
            && !reads.fields.is_empty()
        {
            let result = self
                .sign_result(
                    ResultSigning {
                        workload: &facts.workload,
                        operation: node.operation,
                        caller: authority.caller.as_ref(),
                        reads,
                        payload: std::mem::take(&mut emission.payload),
                        response_bytes: self.ingress_memory_bytes,
                        deadline: deadline.into_std(),
                    },
                    &mut SignedUrls::new(),
                )
                .await;
            match result {
                Ok(payload) => emission.payload = payload,
                Err(error) => return Ok(Err(error.into())),
            }
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod capture_tests;

/// A handler selected from the pulling service's application.
#[derive(Debug)]
pub struct EventHandler<'a> {
    pub route: &'a str,
    pub component: &'a AppComponent,
    pub operation: &'a CanonicalName,
    pub caller: AuthenticatedCaller,
    pub depth: u32,
    pub input: wamn_engine::operation::EventInput,
}

/// Host diagnostics for a delivery. Guest payloads stay in the engine.
#[derive(Debug)]
pub struct HandlerFailure {
    pub type_: HandlerFailureType,
    /// The database failure that ended the attempt. For a handler error, this is
    /// the first statement of the handler that failed.
    pub cause: Option<DatabaseCause>,
    /// A rollback that failed after `type_` had ended the attempt.
    pub rollback: Option<DatabaseFault>,
}

impl From<HandlerFailureType> for HandlerFailure {
    fn from(type_: HandlerFailureType) -> Self {
        Self {
            type_,
            cause: None,
            rollback: None,
        }
    }
}

impl HandlerFailure {
    fn database(type_: HandlerFailureType, step: &'static str, error: &SqlError) -> Self {
        Self {
            cause: Some(DatabaseCause::new(step, error)),
            ..type_.into()
        }
    }
}

/// The reason that a delivery failed.
#[derive(Debug)]
pub enum HandlerFailureType {
    Binding,
    Database,
    ClaimOpen,
    Conflict,
    Invocation,
    DeadlineElapsed,
    Guest(&'static str),
    Stopping,
    RolledBack,
    UnknownCommit,
}

impl OperationHost {
    /// Keep the claim and every SQL call in the same transaction until settlement.
    pub async fn dispatch_event_handler<G: Send>(
        &self,
        handler: EventHandler<'_>,
        binding: &OperationBinding,
        deadline: tokio::time::Instant,
        admit_commit: impl FnOnce() -> Option<G> + Send,
    ) -> Result<(), HandlerFailure> {
        use HandlerFailureType as Failure;
        let facts = self
            .sibling_workload(handler.route)
            .map_err(|_| Failure::Binding)?;
        let component = facts
            .app
            .components
            .iter()
            .find(|component| std::ptr::eq(*component, handler.component))
            .ok_or(Failure::Binding)?;
        let operation = component
            .operations
            .get(handler.operation)
            .filter(|op| op.handler.is_some())
            .ok_or(Failure::Binding)?;
        let authority = facts
            .enter_sibling(
                self,
                handler.route,
                component,
                SiblingAuthority {
                    caller: handler.caller,
                    entry: InvocationEntry::Handler,
                    operation: handler.operation,
                    grant: None,
                    workflow_run: None,
                    depth: handler.depth,
                    read: false,
                },
            )
            .map_err(|_| Failure::Binding)?;
        let scope = authority.id();
        let transaction = if operation.host_transaction {
            let key = handler.input.message_id.as_str();
            let request = ClaimRequest {
                operation: handler.operation,
                key,
                bytes: &wamn_digest::sha256(key.as_bytes()),
            };
            let (transaction, claim) = self
                .begin_claimed_transaction(scope, request, Some("null".into()), &mut false)
                .await
                .map_err(|error| {
                    HandlerFailure::database(Failure::Database, "begin and claim", &error)
                })?;
            if !matches!(claim, Claim::New) {
                transaction.session.rollback().await.map_err(|error| {
                    HandlerFailure::database(Failure::Database, "rollback", &error)
                })?;
                return match claim {
                    Claim::Finished(_) => Ok(()),
                    Claim::Conflict => Err(Failure::Conflict.into()),
                    Claim::OutcomeUnknown => Err(Failure::UnknownCommit.into()),
                    Claim::InProgress => Err(Failure::ClaimOpen.into()),
                    Claim::New => unreachable!(),
                };
            }
            scope_registry::bind_operation_transaction(&self.scopes, scope, &transaction)
                .map_err(|_| Failure::Binding)?;
            Some(transaction)
        } else {
            None
        };
        let result = binding
            .invoke_handler(
                &component.name,
                &self.scopes,
                Arc::from(scope),
                handler.operation.clone(),
                handler.input,
                deadline,
            )
            .await
            .map_err(|_| {
                if tokio::time::Instant::now() >= deadline {
                    Failure::DeadlineElapsed
                } else {
                    Failure::Invocation
                }
            })
            .and_then(|failure| failure.map_or(Ok(()), |name| Err(Failure::Guest(name))));
        if let Some(transaction) = transaction {
            scope_registry::revoke_operation_transaction(&self.scopes, scope);
            if result.is_ok()
                && let Some(_permission) = admit_commit()
            {
                return transaction
                    .session
                    .commit(self.scopes.execution(scope))
                    .await
                    .map_err(|failure| {
                        let (type_, error) = match failure {
                            CommitFailure::RolledBack(error) => (Failure::RolledBack, error),
                            CommitFailure::Uncertain(error) => (Failure::UnknownCommit, error),
                        };
                        HandlerFailure::database(type_, "commit", &error)
                    });
            }
            let type_ = result.err().unwrap_or(Failure::Stopping);
            let cause = matches!(type_, Failure::Guest(_))
                .then(|| transaction.session.statement_fault())
                .flatten()
                .map(|fault| DatabaseCause {
                    step: "handler statement",
                    fault,
                });
            // Stop the rollback here, so that the caller gets the handler error.
            let rollback = transaction.session.rollback_before(deadline).await;
            return Err(HandlerFailure {
                type_,
                cause,
                rollback: rollback.err().map(|error| (&error).into()),
            });
        }
        result.map_err(Into::into)
    }
}
