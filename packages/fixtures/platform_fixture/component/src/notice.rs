use wamn_guest::topic::{PublishError, publish};

/// The declared error of each publish refusal.
fn code(error: &PublishError) -> &'static str {
    match error {
        PublishError::InvalidTopic(_) => "invalid_topic",
        PublishError::TooLarge => "too_large",
        PublishError::ReadOperation => "read_operation",
        PublishError::Unavailable => "unavailable",
    }
}

mod record {
    use super::{code, publish};
    use crate::exports::platform_fixture::notice::record as contract;
    use wamn_guest::postgres_statements::Transaction;
    mod operation {
        use super::contract;
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../target/wamn/platform_fixture/wit/notice_record_operation.rs"
        ));
    }
    mod sql {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../target/wamn/platform_fixture/wamn/notice_record.rs"
        ));
    }

    async fn handle(
        transaction: &mut Transaction,
        request: contract::RecordRequest,
    ) -> Result<contract::RecordResult, contract::RecordError> {
        let row = sql::save(transaction, request.idempotency_key)
            .await
            .map_err(|_| operation::map_error("internal_error", |_| None))?;
        for _ in 0..request.copies {
            publish(&request.topic, &request.body)
                .await
                .map_err(|error| operation::map_error(code(&error), |_| None))?;
        }
        Ok(contract::RecordResult { id: row.id })
    }
    operation::export_operation!(
        crate::Component,
        contract,
        crate::wamn::node::types,
        handle,
        operation
    );
}

mod send {
    use super::{code, publish};
    use crate::exports::platform_fixture::notice::send as contract;
    mod operation {
        use super::contract;
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../target/wamn/platform_fixture/wit/notice_send_operation.rs"
        ));
    }

    async fn handle(
        (): &mut (),
        request: contract::SendRequest,
    ) -> Result<contract::SendResult, contract::SendError> {
        publish(&request.topic, request.body)
            .await
            .map_err(|error| operation::map_error(code(&error), |_| None))?;
        Ok(contract::SendResult {
            topic: request.topic,
        })
    }
    operation::export_operation!(
        crate::Component,
        contract,
        crate::wamn::node::types,
        (),
        handle,
        operation
    );
}
