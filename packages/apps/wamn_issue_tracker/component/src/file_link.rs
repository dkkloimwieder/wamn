use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{Transaction, Uuid};

use crate::exports::wamn_issue_tracker::issue::attach_file as contract_add;
use crate::exports::wamn_issue_tracker::issue::detach_file as contract_remove;

mod statement_add {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_attach_file.rs"
    ));
}

mod operation_add {
    use super::contract_add as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_attach_file_operation.rs"
    ));
}

mod statement_remove {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_detach_file.rs"
    ));
}

mod operation_remove {
    use super::contract_remove as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_detach_file_operation.rs"
    ));
}

async fn add(
    transaction: &mut Transaction,
    request: contract_add::AttachFileRequest,
) -> Result<contract_add::AttachFileResult, contract_add::AttachFileError> {
    let row =
        statement_add::insert_link(transaction, Uuid(request.issue_id), Uuid(request.file_id))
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
                let error = Error::from_statement(&error, &Constraints::NONE, "issue.attach_file");
                operation_add::map_error(error.literal(), |key| error.detail(key))
            })?;
    let id = row.id.ok_or_else(|| {
        contract_add::AttachFileError::NotFound(contract_add::NotFoundDetail {
            field: "issue_id".into(),
            id: row.issue_id.0,
        })
    })?;
    Ok(contract_add::AttachFileResult { id: id.0 })
}

async fn remove(
    transaction: &mut Transaction,
    request: contract_remove::DetachFileRequest,
) -> Result<contract_remove::DetachFileResult, contract_remove::DetachFileError> {
    let row =
        statement_remove::delete_link(transaction, Uuid(request.issue_id), Uuid(request.file_id))
            .await
            .map_err(|error| {
                let error = Error::from_statement(&error, &Constraints::NONE, "issue.detach_file");
                operation_remove::map_error(error.literal(), |key| error.detail(key))
            })?;
    let id = row.id.ok_or_else(|| {
        contract_remove::DetachFileError::NotFound(contract_remove::NotFoundDetail {
            field: "issue_id".into(),
            id: row.issue_id.0,
        })
    })?;
    Ok(contract_remove::DetachFileResult { id: id.0 })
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
