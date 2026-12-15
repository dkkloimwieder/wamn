use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{StatementError, TimestampTz, Transaction, Uuid};

use crate::exports::wamn_issue_tracker::issue::edit as contract;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_edit.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_edit_operation.rs"
    ));
}

fn invalid(field: &str) -> contract::EditError {
    operation::map_error("invalid_input", |key| {
        (key == "field").then(|| field.to_owned())
    })
}

fn statement_error(
    error: &StatementError,
    scheduled_start_only: bool,
    actual_start_only: bool,
) -> contract::EditError {
    if let Some((literal, field)) =
        crate::issue_constraint_field(error, scheduled_start_only, actual_start_only)
    {
        return operation::map_error(literal, |key| (key == "field").then(|| field.to_owned()));
    }
    let error = Error::from_statement(error, &Constraints::NONE, "issue.edit");
    operation::map_error(error.literal(), |key| error.detail(key))
}

async fn handle(
    transaction: &mut Transaction,
    request: contract::EditRequest,
) -> Result<contract::EditResult, contract::EditError> {
    if let Some(title) = request.title.as_deref() {
        crate::check_issue_title(title)
            .map_err(|error| operation::map_error(error.literal(), |key| error.detail(key)))?;
    }
    if let Some(Some(app)) = &request.app
        && !crate::valid_app(app)
    {
        return Err(invalid("app"));
    }
    let scheduled_start_only =
        request.scheduled_start_at.is_some() && request.scheduled_end_at.is_none();
    let actual_start_only = request.actual_start_at.is_some() && request.actual_end_at.is_none();
    let map_statement_error =
        |error| statement_error(&error, scheduled_start_only, actual_start_only);
    if request.parent_id.is_some() {
        crate::open::lock_graph(transaction)
            .await
            .map_err(map_statement_error)?;
    }
    let row = statement::edit_issue(
        transaction,
        Uuid(request.id),
        request.expected_row_version,
        request.title,
        request.type_id,
        request.priority_id,
        request.description,
        request.acceptance_criteria,
        request.assignee_id.is_some(),
        request.assignee_id.flatten().map(Uuid),
        request.parent_id.is_some(),
        request.parent_id.flatten().map(Uuid),
        request.app.is_some(),
        request.app.flatten(),
        request.scheduled_start_at.is_some(),
        request.scheduled_start_at.flatten().map(TimestampTz),
        request.scheduled_end_at.is_some(),
        request.scheduled_end_at.flatten().map(TimestampTz),
        request.actual_start_at.is_some(),
        request.actual_start_at.flatten().map(TimestampTz),
        request.actual_end_at.is_some(),
        request.actual_end_at.flatten().map(TimestampTz),
    )
    .await
    .map_err(map_statement_error)?;

    match row.refusal.as_deref() {
        None => Ok(contract::EditResult {
            id: row.id.0,
            row_version: row.row_version.ok_or(contract::EditError::InternalError)?,
        }),
        Some("not_found") => Err(contract::EditError::NotFound(contract::NotFoundDetail {
            field: "id".into(),
            id: row.id.0,
        })),
        Some("stale_revision") => Err(contract::EditError::StaleRevision(
            contract::StaleRevisionDetail {
                expected_row_version: request.expected_row_version,
                observed_row_version: row.row_version.ok_or(contract::EditError::InternalError)?,
            },
        )),
        Some("hierarchy_cycle") => Err(contract::EditError::HierarchyCycle),
        Some("hierarchy_too_deep") => Err(contract::EditError::HierarchyTooDeep),
        Some("content_required") => Err(contract::EditError::ContentRequired),
        Some(_) => Err(contract::EditError::InternalError),
    }
}

operation::export_operation!(
    crate::Component,
    contract,
    crate::wamn::node::types,
    handle,
    operation
);
