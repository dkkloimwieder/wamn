use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{Connection, Uuid};

use crate::exports::wamn_issue_tracker::issue::blocker_summary as contract;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_blocker_summary.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_blocker_summary_operation.rs"
    ));
}

async fn read(
    connection: &mut Connection,
    request: contract::BlockerSummaryRequest,
) -> Result<contract::BlockerSummaryResult, contract::BlockerSummaryError> {
    let rows = statement::blocker_summary(connection, Uuid(request.issue_id))
        .await
        .map_err(|error| {
            let error = Error::from_statement(&error, &Constraints::NONE, "issue.blocker_summary");
            operation::map_error(error.literal(), |key| error.detail(key))
        })?;
    Ok(contract::BlockerSummaryResult {
        rows: rows
            .into_iter()
            .map(|row| operation::row!(row, contract::BlockerSummaryRow))
            .collect(),
    })
}

operation::export_operation!(
    crate::Component,
    contract,
    crate::wamn::node::types,
    Connection::new(),
    read,
    operation
);
