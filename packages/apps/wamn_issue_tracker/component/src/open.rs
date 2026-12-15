use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{StatementError, TimestampTz, Transaction, Uuid};

use crate::exports::wamn_issue_tracker::issue::open as contract;
use crate::generated::data::sequences::issue;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_open.rs"
    ));
}

pub(super) use statement::lock_graph;

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_open_operation.rs"
    ));
}

fn invalid(field: &str) -> contract::OpenError {
    operation::map_error("invalid_input", |key| {
        (key == "field").then(|| field.to_owned())
    })
}

fn invalid_reference(field: &str) -> contract::OpenError {
    contract::OpenError::InvalidReference(contract::InvalidReferenceDetail {
        field: field.into(),
    })
}

fn statement_error(error: &StatementError) -> contract::OpenError {
    if let Some((literal, field)) = crate::issue_constraint_field(error, false, false) {
        return operation::map_error(literal, |key| (key == "field").then(|| field.to_owned()));
    }
    let error = Error::from_statement(error, &Constraints::NONE, "issue.open");
    operation::map_error(error.literal(), |key| error.detail(key))
}

async fn handle(
    transaction: &mut Transaction,
    request: contract::OpenRequest,
) -> Result<contract::OpenResult, contract::OpenError> {
    crate::check_issue_title(&request.title)
        .map_err(|error| operation::map_error(error.literal(), |key| error.detail(key)))?;
    if request
        .app
        .as_deref()
        .is_some_and(|app| !crate::valid_app(app))
    {
        return Err(invalid("app"));
    }
    lock_graph(transaction)
        .await
        .map_err(|error| statement_error(&error))?;
    let number = issue::next()
        .await
        .map_err(|error| statement_error(&error))?;
    let row = statement::insert_issue(
        transaction,
        number,
        request.title,
        request.type_id,
        request.description,
        request.acceptance_criteria,
        request.priority_id,
        request.assignee_id.map(Uuid),
        request.parent_id.map(Uuid),
        request.app,
        request.scheduled_start_at.map(TimestampTz),
        request.scheduled_end_at.map(TimestampTz),
        request.actual_start_at.map(TimestampTz),
        request.actual_end_at.map(TimestampTz),
    )
    .await
    .map_err(|error| statement_error(&error))?;

    match row.refusal.as_deref() {
        None => Ok(contract::OpenResult {
            id: row.id.ok_or(contract::OpenError::InternalError)?.0,
            number: row.number.ok_or(contract::OpenError::InternalError)?,
            row_version: row.row_version.ok_or(contract::OpenError::InternalError)?,
        }),
        Some("invalid_reference") => Err(invalid_reference("parent")),
        Some("hierarchy_too_deep") => Err(contract::OpenError::HierarchyTooDeep),
        Some(_) => Err(contract::OpenError::InternalError),
    }
}

operation::export_operation!(
    crate::Component,
    contract,
    crate::wamn::node::types,
    handle,
    operation
);
