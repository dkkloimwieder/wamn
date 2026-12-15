use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{StatementError, Transaction, Uuid};

use crate::exports::wamn_issue_tracker::issue::reorder as contract;
use crate::open::lock_graph;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_reorder.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_reorder_operation.rs"
    ));
}

fn statement_error(error: &StatementError) -> Error {
    Error::from_statement(error, &Constraints::NONE, "issue.reorder")
}

async fn write(
    transaction: &mut Transaction,
    request: contract::ReorderRequest,
) -> Result<contract::ReorderResult, Error> {
    let (target, after, field) = match (request.before_id, request.after_id) {
        (Some(target), None) => (target, false, "before_id"),
        (None, Some(target)) => (target, true, "after_id"),
        _ => return Err(Error::invalid("before_id")),
    };
    if request.id == target {
        return Err(Error::invalid(field));
    }
    lock_graph(transaction)
        .await
        .map_err(|error| statement_error(&error))?;
    let row = statement::move_issue(transaction, Uuid(request.id), Uuid(target), after)
        .await
        .map_err(|error| statement_error(&error))?;
    if let Some(field) = row.missing_field {
        return Err(Error::NotFound {
            field,
            id: row.id.0,
        });
    }
    Ok(contract::ReorderResult { id: row.id.0 })
}

async fn handle(
    transaction: &mut Transaction,
    request: contract::ReorderRequest,
) -> Result<contract::ReorderResult, contract::ReorderError> {
    write(transaction, request)
        .await
        .map_err(|error| operation::map_error(error.literal(), |key| error.detail(key)))
}

operation::export_operation!(
    crate::Component,
    contract,
    crate::wamn::node::types,
    handle,
    operation
);
