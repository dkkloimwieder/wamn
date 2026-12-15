use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{Connection, Uuid};

use crate::exports::wamn_issue_tracker::document::issues as contract_issues;
use crate::exports::wamn_issue_tracker::issue::documents as contract_documents;

mod statement_documents {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_documents.rs"
    ));
}

mod operation_documents {
    use super::contract_documents as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_documents_operation.rs"
    ));
}

mod statement_issues {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/document_issues.rs"
    ));
}

mod operation_issues {
    use super::contract_issues as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/document_issues_operation.rs"
    ));
}

async fn read_documents(
    connection: &mut Connection,
    request: contract_documents::DocumentsRequest,
) -> Result<contract_documents::DocumentsResult, contract_documents::DocumentsError> {
    let rows = statement_documents::documents(
        connection,
        Uuid(request.issue_id),
        request.after_cursor.map(Uuid),
    )
    .await
    .map_err(|error| {
        let error = Error::from_statement(&error, &Constraints::NONE, "issue.documents");
        operation_documents::map_error(error.literal(), |key| error.detail(key))
    })?;
    Ok(contract_documents::DocumentsResult {
        rows: rows
            .into_iter()
            .map(|row| operation_documents::row!(row, contract_documents::DocumentsRow))
            .collect(),
    })
}

async fn read_issues(
    connection: &mut Connection,
    request: contract_issues::IssuesRequest,
) -> Result<contract_issues::IssuesResult, contract_issues::IssuesError> {
    let rows = statement_issues::issues(
        connection,
        Uuid(request.document_id),
        request.after_cursor.map(Uuid),
    )
    .await
    .map_err(|error| {
        let error = Error::from_statement(&error, &Constraints::NONE, "document.issues");
        operation_issues::map_error(error.literal(), |key| error.detail(key))
    })?;
    Ok(contract_issues::IssuesResult {
        rows: rows
            .into_iter()
            .map(|row| operation_issues::row!(row, contract_issues::IssuesRow))
            .collect(),
    })
}

operation_documents::export_operation!(
    crate::Component,
    contract_documents,
    crate::wamn::node::types,
    Connection::new(),
    read_documents,
    operation_documents
);

operation_issues::export_operation!(
    crate::Component,
    contract_issues,
    crate::wamn::node::types,
    Connection::new(),
    read_issues,
    operation_issues
);
