//! Record a delivery and keep its existing row on redelivery.
use super::exports::wamn_integration::log::append as contract;
use wamn_guest::postgres_statements::Transaction;
mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_integration/wit/log_append_operation.rs"
    ));
}
#[expect(
    dead_code,
    reason = "the insert returns delivery_id, which the reply does not use"
)]
mod sql {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_integration/wamn/log_append.rs"
    ));
}

fn appended(record_id: String, row: Option<sql::AppendLogRow>) -> contract::AppendResult {
    contract::AppendResult {
        record_id: row.map_or(record_id, |row| row.record_id),
    }
}

async fn append(
    transaction: &mut Transaction,
    request: contract::AppendRequest,
) -> Result<contract::AppendResult, super::NodeError> {
    let row = sql::append_log(transaction, request.delivery_id, request.record_id.clone())
        .await
        .map_err(|error| super::statement_error(&error))?;
    Ok(appended(request.record_id, row))
}
export_operation!(
    contract,
    operation,
    AppendItem,
    AppendOutcome,
    AppendError,
    wamn_guest::postgres_statements::operation_transaction()
        .await
        .map_err(|error| super::statement_error(&error))?,
    append
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duplicate_append_returns_the_same_record_id() {
        assert_eq!(
            appended(
                "item-1".into(),
                Some(sql::AppendLogRow {
                    delivery_id: "d".into(),
                    record_id: "item-1".into(),
                })
            )
            .record_id,
            appended("item-1".into(), None).record_id
        );
    }
}
