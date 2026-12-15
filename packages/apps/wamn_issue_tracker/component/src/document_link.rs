use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{Transaction, Uuid};

use crate::exports::wamn_issue_tracker::issue::link_document as contract_add;
use crate::exports::wamn_issue_tracker::issue::unlink_document as contract_remove;

mod statement_add {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_link_document.rs"
    ));
}

mod operation_add {
    use super::contract_add as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_link_document_operation.rs"
    ));
}

mod statement_remove {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_unlink_document.rs"
    ));
}

mod operation_remove {
    use super::contract_remove as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_unlink_document_operation.rs"
    ));
}

async fn add(
    transaction: &mut Transaction,
    request: contract_add::LinkDocumentRequest,
) -> Result<contract_add::LinkDocumentResult, contract_add::LinkDocumentError> {
    let row = statement_add::insert_link(
        transaction,
        Uuid(request.issue_id),
        Uuid(request.document_id),
    )
    .await
    .map_err(|error| {
        if let Some(refusal) = crate::relationship_constraint_refusal(&error) {
            return operation_add::map_error(refusal.0, |key| {
                (key == "field")
                    .then_some(refusal.1)
                    .flatten()
                    .map(str::to_owned)
            });
        }
        let error = Error::from_statement(&error, &Constraints::NONE, "issue.link_document");
        operation_add::map_error(error.literal(), |key| error.detail(key))
    })?;
    let id = row.id.ok_or_else(|| {
        contract_add::LinkDocumentError::NotFound(contract_add::NotFoundDetail {
            field: "issue_id".into(),
            id: row.issue_id.0,
        })
    })?;
    Ok(contract_add::LinkDocumentResult { id: id.0 })
}

async fn remove(
    transaction: &mut Transaction,
    request: contract_remove::UnlinkDocumentRequest,
) -> Result<contract_remove::UnlinkDocumentResult, contract_remove::UnlinkDocumentError> {
    let row = statement_remove::delete_link(
        transaction,
        Uuid(request.issue_id),
        Uuid(request.document_id),
    )
    .await
    .map_err(|error| {
        let error = Error::from_statement(&error, &Constraints::NONE, "issue.unlink_document");
        operation_remove::map_error(error.literal(), |key| error.detail(key))
    })?;
    let id = row.id.ok_or_else(|| {
        contract_remove::UnlinkDocumentError::NotFound(contract_remove::NotFoundDetail {
            field: "issue_id".into(),
            id: row.issue_id.0,
        })
    })?;
    Ok(contract_remove::UnlinkDocumentResult { id: id.0 })
}

operation_add::export_operation!(
    crate::Component,
    contract_add,
    crate::wamn::node::types,
    add,
    operation_add
);

operation_remove::export_operation!(
    crate::Component,
    contract_remove,
    crate::wamn::node::types,
    remove,
    operation_remove
);
