//! Streaming SQL and handles borrowed from the host operation transaction.

use std::sync::{Arc, Weak};

use wamn_authority::effect_span::{
    EffectIdentity, EffectRun, effect_span, record_effect_ms, record_graph,
};
use wamn_engine::invocation_scope::InvocationScopes;
use wash_runtime::engine::ctx::{ActiveCtx, SharedCtx};
use wash_runtime::wasmtime::component::{Accessor, Resource};

use super::operation_sql::Transaction;
use super::{OperationHost, PgError, SqlValue, WAMN_POSTGRES_ID, scope_registry, statement_wit};

/// Guest handle of the operation's transaction.
#[derive(Debug)]
pub struct PgStatementTransaction {
    pub(super) transaction: Weak<Transaction>,
    pub(super) owner_scope: String,
}

pub(super) fn plugin_of(ctx: &ActiveCtx<'_>) -> wash_runtime::wasmtime::Result<Arc<OperationHost>> {
    ctx.try_get_plugin::<OperationHost>(WAMN_POSTGRES_ID)
}

/// This histogram records guest database call durations in milliseconds.
/// The published histogram uses the `db.operation` and `wamn.project` labels.
static QUERY_DURATION_MS: std::sync::LazyLock<opentelemetry::metrics::Histogram<f64>> =
    std::sync::LazyLock::new(|| {
        opentelemetry::global::meter("wamn-postgres")
            .f64_histogram("wamn.postgres.query.duration_ms")
            .with_description("wamn:postgres guest DB call latency in ms, by db.operation")
            .build()
    });

/// The operation label of [`QUERY_DURATION_MS`]. Frozen with the instrument.
const DB_OPERATION: &str = "db.operation";

/// Record one guest DB call's elapsed time on [`QUERY_DURATION_MS`]. `op` matches
/// the `db_span` operation; `project` is the executing component's project.
pub(super) fn record_query_ms(
    op: &'static str,
    project: &wamn_registry::ProjectId,
    elapsed: std::time::Duration,
) {
    record_effect_ms(
        &QUERY_DURATION_MS,
        DB_OPERATION,
        op,
        project.as_str(),
        elapsed,
    );
}

/// Create a `wamn.postgres` span for a guest call in the authenticated project.
///
/// The span records PostgreSQL fields and the shared [`effect_span`] identity fields.
///
/// The invocation scope supplies the run and graph for workflow node calls.
/// SQL uses the transaction identity.
pub(super) fn db_span_for_project(
    plugin: &OperationHost,
    component_id: &str,
    project: &wamn_registry::ProjectId,
    op: &'static str,
) -> tracing::Span {
    let project_env_key = scope_registry::project_env_key_for(&plugin.scopes, component_id);
    let run = scope_registry::current_run_for(&plugin.scopes, component_id);
    let span = effect_span!(
        "wamn.postgres",
        EffectIdentity {
            project_env_key: project_env_key.as_ref(),
            project: project.as_str(),
            component: component_id,
        },
        run.as_ref().map(|run| EffectRun {
            run_id: run,
            requirement: "",
        }),
        db.system = "postgresql",
        db.operation = op,
    );
    let invocation = scope_registry::invocation(&plugin.scopes, component_id);
    record_graph(
        &span,
        invocation
            .as_ref()
            .map(wamn_connection::connection::ConnectionInvocation::effect_graph),
    );
    span
}

impl statement_wit::Host for ActiveCtx<'_> {}
impl<T: 'static + Send> statement_wit::HostWithStore<T> for SharedCtx {
    fn operation_transaction(
        accessor: &Accessor<T, Self>,
    ) -> impl std::future::Future<
        Output = wash_runtime::wasmtime::Result<Result<Resource<PgStatementTransaction>, PgError>>,
    > + Send {
        std::future::ready(lend_operation_transaction(accessor))
    }
}

impl<T: 'static + Send> statement_wit::HostTransactionWithStore<T> for SharedCtx {
    async fn query(
        accessor: &Accessor<T, Self>,
        rep: Resource<PgStatementTransaction>,
        sql: String,
        params: Vec<SqlValue>,
    ) -> super::query::QueryResult {
        super::query::transaction_query(accessor, &rep, sql, params).await
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "the generated destructor only releases a borrowed handle"
)]
impl statement_wit::HostTransaction for ActiveCtx<'_> {
    async fn drop(
        &mut self,
        rep: Resource<PgStatementTransaction>,
    ) -> wash_runtime::wasmtime::Result<()> {
        drop(self.table.delete(rep)?);
        Ok(())
    }
}

fn lend_operation_transaction<T: 'static>(
    accessor: &Accessor<T, SharedCtx>,
) -> wash_runtime::wasmtime::Result<Result<Resource<PgStatementTransaction>, PgError>> {
    accessor.with(|mut access| {
        let ctx = access.get();
        let plugin = plugin_of(&ctx)?;
        let handle = match operation_transaction_handle(&plugin.scopes, &ctx.component_id) {
            Ok(handle) => handle,
            Err(error) => return Ok(Err(error)),
        };
        ctx.table.push(handle).map(Ok).map_err(Into::into)
    })
}

fn operation_transaction_handle(
    scopes: &InvocationScopes,
    scope: &str,
) -> Result<PgStatementTransaction, PgError> {
    let Some(transaction) = scope_registry::operation_transaction_for(scopes, scope) else {
        // Reads and operations that declared a transaction can lose their binding on revocation.
        if let Some(operation) = scopes
            .read::<scope_registry::Authority, _>(scope, |record| {
                let name = record.identity.operation.as_ref()?;
                let app = record.app.as_ref()?;
                let policy = app
                    .components
                    .iter()
                    .find_map(|component| component.operations.get(name))?;
                (!record.read && !policy.host_transaction).then(|| name.clone())
            })
            .flatten()
        {
            tracing::error!(
                operation = operation.as_str(),
                "No operation transaction is bound. Declare transaction = \"explicit_per_input\""
            );
        }
        return Err(PgError::PermissionDenied);
    };
    Ok(PgStatementTransaction {
        transaction: Arc::downgrade(&transaction.session),
        owner_scope: scope.to_owned(),
    })
}

impl super::bindings::named_imports::wamn::postgres::statements::Host for ActiveCtx<'_> {}

impl<T: 'static + Send> super::bindings::named_imports::wamn::postgres::statements::HostWithStore<T>
    for SharedCtx
{
    fn operation_transaction(
        accessor: &Accessor<T, Self>,
        _id: super::NamedStatements,
    ) -> impl std::future::Future<
        Output = wash_runtime::wasmtime::Result<Result<Resource<PgStatementTransaction>, PgError>>,
    > + Send {
        std::future::ready(lend_operation_transaction(accessor))
    }
}
impl<T: 'static + Send>
    super::bindings::named_imports::wamn::postgres::statements::HostTransactionWithStore<T>
    for SharedCtx
{
    async fn query(
        accessor: &Accessor<T, Self>,
        _id: super::NamedStatements,
        rep: Resource<PgStatementTransaction>,
        sql: String,
        params: Vec<SqlValue>,
    ) -> super::query::QueryResult {
        super::query::transaction_query(accessor, &rep, sql, params).await
    }
}
#[expect(
    clippy::unused_async_trait_impl,
    reason = "the generated destructor only releases a borrowed handle"
)]
impl super::bindings::named_imports::wamn::postgres::statements::HostTransaction for ActiveCtx<'_> {
    async fn drop(
        &mut self,
        _id: super::NamedStatements,
        rep: Resource<PgStatementTransaction>,
    ) -> wash_runtime::wasmtime::Result<()> {
        drop(self.table.delete(rep)?);
        Ok(())
    }
}

#[test]
fn missing_transaction_reports_the_admitted_operation_once() {
    use crate::bound_http::tests::{capture_calls, fields};

    let scopes = InvocationScopes::default();
    let operation = "orders:order/send@1.0.0";
    let transacted = "orders:order/record@1.0.0";
    let app = serde_json::from_value(serde_json::json!({
        "org": "acme", "project": "shop", "env": "dev", "app": "sales",
        "grant-cache-seconds": 0, "components": [{
            "name": "orders", "package": "orders", "connections": [],
            "digest": wamn_digest::bytes_sha256(b"orders"),
            "operations": {
                (operation): {"component": "orders", "public": false, "host-transaction": false},
                (transacted): {"component": "orders", "public": false, "host-transaction": true}
            }
        }]
    }))
    .unwrap();
    scopes.update::<scope_registry::Authority, _>("call", |record| {
        record.app = Some(Arc::new(app));
        record.identity.operation = Some(operation.parse().unwrap());
    });
    let (_guard, events) = capture_calls(true);
    let denied = || {
        assert!(matches!(
            operation_transaction_handle(&scopes, "call"),
            Err(PgError::PermissionDenied)
        ));
    };
    denied();
    let event = events.try_recv().unwrap();
    assert_eq!(event["severity"], "error");
    assert_eq!(fields(&event)["operation"], operation);
    assert!(
        event["message"]
            .as_str()
            .unwrap()
            .contains(r#"transaction = "explicit_per_input""#)
    );
    scopes.update::<scope_registry::Authority, _>("call", |record| {
        record.identity.operation = Some(transacted.parse().unwrap());
    });
    denied();
    scopes.revoke("call");
    denied();
    assert!(events.try_recv().is_err());
}
