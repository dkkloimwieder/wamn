use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{Transaction, Uuid};

use crate::exports::wamn_issue_tracker::issue::status_change as contract;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_status_change.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_status_change_operation.rs"
    ));
}

async fn handle(
    transaction: &mut Transaction,
    request: contract::StatusChangeRequest,
) -> Result<contract::StatusChangeResult, contract::StatusChangeError> {
    use contract::StatusChangeError;

    let row = statement::change_status(
        transaction,
        Uuid(request.id),
        request.expected_row_version,
        request.status_id,
    )
    .await
    .map_err(|error| {
        let error = Error::from_statement(&error, &Constraints::NONE, "issue.status_change");
        operation::map_error(error.literal(), |key| error.detail(key))
    })?;

    match row.refusal.as_deref() {
        None => Ok(contract::StatusChangeResult {
            id: row.id.0,
            row_version: row.row_version.ok_or(StatusChangeError::InternalError)?,
        }),
        Some("not_found") => Err(StatusChangeError::NotFound(contract::NotFoundDetail {
            field: "id".into(),
            id: row.id.0,
        })),
        Some("stale_revision") => Err(StatusChangeError::StaleRevision(
            contract::StaleRevisionDetail {
                expected_row_version: request.expected_row_version,
                observed_row_version: row.row_version.ok_or(StatusChangeError::InternalError)?,
            },
        )),
        Some("content_required") => Err(StatusChangeError::ContentRequired),
        Some("invalid_reference") => Err(StatusChangeError::InvalidReference(
            contract::InvalidReferenceDetail {
                field: "status".into(),
            },
        )),
        Some(_) => Err(StatusChangeError::InternalError),
    }
}

operation::export_operation!(
    crate::Component,
    contract,
    crate::wamn::node::types,
    handle,
    operation
);
