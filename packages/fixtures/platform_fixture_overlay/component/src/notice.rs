use crate::exports::platform_fixture_overlay::notice::record as contract;
use crate::platform_fixture::notice::record as base;
use crate::wamn::node::types::{ErrorDetail, NodeContext, NodeError};

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/platform_fixture_overlay/wit/notice_record_operation.rs"
    ));
}

/// The declared error for each error of the base command.
fn failure(error: &base::RecordError) -> contract::RecordError {
    use contract::RecordError as Error;
    match error {
        base::RecordError::InvalidTopic => Error::InvalidTopic,
        base::RecordError::ReadOperation => Error::ReadOperation,
        base::RecordError::Retry => Error::Retry,
        base::RecordError::Timeout => Error::Timeout,
        base::RecordError::TooLarge => Error::TooLarge,
        base::RecordError::Unavailable => Error::Unavailable,
        base::RecordError::IdempotencyConflict(_)
        | base::RecordError::InternalError
        | base::RecordError::InvalidInput(_)
        | base::RecordError::PermissionDenied(_) => Error::InternalError,
    }
}

impl contract::Guest for crate::Component {
    async fn run(
        context: NodeContext,
        input: operation::Input,
    ) -> Result<operation::Output, NodeError> {
        operation::validate(&input).map_err(|error| {
            NodeError::InvalidInput(ErrorDetail {
                message: error.context().into(),
                code: Some("invalid_input".into()),
            })
        })?;
        Ok(operation::run(input, &mut (), async |(), request| {
            let item = base::RecordItem {
                request_id: request.idempotency_key.clone(),
                input: Ok(base::RecordRequest {
                    idempotency_key: request.idempotency_key,
                    topic: request.topic,
                    body: request.body,
                    copies: request.copies,
                }),
            };
            let rows = base::run(context.clone(), vec![item])
                .await
                .map_err(|_| contract::RecordError::InternalError)?;
            let [row]: [base::RecordOutcome; 1] = rows
                .try_into()
                .map_err(|_| contract::RecordError::InternalError)?;
            row.outcome
                .map(|row| contract::RecordResult { id: row.id })
                .map_err(|error| failure(&error))
        })
        .await)
    }
}
