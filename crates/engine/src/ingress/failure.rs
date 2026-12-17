//! Observe each operation result before it crosses the guest boundary.
use super::CallerResource;
use crate::entry_operation::operation::{HostWithStore, Refusal};
use crate::operation::node_types::{Emission, NodeContext, NodeError};
use wash_runtime::engine::ctx::ActiveCtx;
use wash_runtime::wasmtime::{
    Result as HostResult,
    component::{Accessor, HasData, Resource},
};

/// Link an operation host with failure reporting for signed requests.
#[derive(Debug)]
pub struct ObservedOperation<H>(std::marker::PhantomData<H>);
impl<H: 'static> HasData for ObservedOperation<H> {
    type Data<'a> = ActiveCtx<'a>;
}

impl<T: Send + 'static, H> HostWithStore<T> for ObservedOperation<H>
where
    H: HostWithStore<T> + for<'a> HasData<Data<'a> = ActiveCtx<'a>> + 'static,
{
    async fn authorize(
        accessor: &Accessor<T, Self>,
        caller: Option<Resource<CallerResource>>,
        operation: String,
    ) -> HostResult<Result<(), Refusal>> {
        let host = accessor.with_getter::<H>(accessor.getter());
        record(
            accessor,
            H::authorize(&host, caller, operation).await,
            refusal_failure,
        )
    }

    async fn invoke(
        accessor: &Accessor<T, Self>,
        operation: String,
        context: NodeContext,
        input: String,
    ) -> HostResult<Result<Emission, NodeError>> {
        let host = accessor.with_getter::<H>(accessor.getter());
        record(
            accessor,
            H::invoke(&host, operation, context, input).await,
            node_failure,
        )
    }

    async fn sign_result(
        accessor: &Accessor<T, Self>,
        payload: String,
    ) -> HostResult<Result<String, NodeError>> {
        let host = accessor.with_getter::<H>(accessor.getter());
        record(accessor, H::sign_result(&host, payload).await, node_failure)
    }

    async fn finish_read(accessor: &Accessor<T, Self>) -> HostResult<Result<(), Refusal>> {
        let host = accessor.with_getter::<H>(accessor.getter());
        record(accessor, H::finish_read(&host).await, refusal_failure)
    }

    async fn invoke_write(
        accessor: &Accessor<T, Self>,
        caller: Option<Resource<CallerResource>>,
        attachment: String,
        operation: String,
        context: NodeContext,
        input: String,
    ) -> HostResult<Result<Result<String, NodeError>, Refusal>> {
        let host = accessor.with_getter::<H>(accessor.getter());
        let result = H::invoke_write(&host, caller, attachment, operation, context, input).await;
        record(accessor, result, |result| match result {
            Ok(node) => node_failure(node),
            Err(_) => refusal_failure(result),
        })
    }

    async fn wal_position(accessor: &Accessor<T, Self>) -> HostResult<Result<String, Refusal>> {
        H::wal_position(&accessor.with_getter::<H>(accessor.getter())).await
    }
}

fn record<T: Send + 'static, H: 'static, R>(
    accessor: &Accessor<T, ObservedOperation<H>>,
    result: HostResult<R>,
    failure: fn(&R) -> Option<&'static str>,
) -> HostResult<R> {
    if let Some(name) = match &result {
        Ok(value) => failure(value),
        Err(_) => Some("execution_failed"),
    } {
        accessor.with(|mut access| {
            // Both hosts set ingress poolSize to zero, so each HTTP request gets a fresh store.
            // The guest calls authenticate once per request, leaving at most one caller here.
            if let Some(event) = access
                .get()
                .table
                .iter_mut()
                .find_map(|entry| entry.downcast_mut::<CallerResource>()?.event.as_mut())
            {
                event.operation_failure.get_or_insert(name);
            }
        });
    }
    result
}

fn node_failure<R>(result: &Result<R, NodeError>) -> Option<&'static str> {
    Some(match result.as_ref().err()? {
        NodeError::InvalidInput(_) => "invalid_input",
        NodeError::Terminal(_) => "terminal",
        NodeError::Retryable(_) => "retryable",
        NodeError::RateLimited(_) => "rate_limited",
        NodeError::Cancelled => "cancelled",
    })
}
fn refusal_failure<R>(result: &Result<R, Refusal>) -> Option<&'static str> {
    Some(match result.as_ref().err()? {
        Refusal::UnknownOperation => "unknown_operation",
        Refusal::GrantDenied => "grant_denied",
        Refusal::InvalidCaller => "invalid_caller",
        Refusal::NotBegun => "not_begun",
        Refusal::AlreadyBegun => "already_begun",
        Refusal::Postgres(_) => "postgres",
        Refusal::ReadsClaimNothing => "reads_claim_nothing",
        Refusal::OutcomeUnknown => "outcome_unknown",
        Refusal::ResultSigningFailed => "result_signing_failed",
    })
}
