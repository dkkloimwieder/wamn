use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{Connection, Uuid};

use crate::exports::wamn_issue_tracker::issue::files as contract;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_files.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_files_operation.rs"
    ));
}

async fn read(
    connection: &mut Connection,
    request: contract::FilesRequest,
) -> Result<contract::FilesResult, contract::FilesError> {
    let rows = statement::files(
        connection,
        Uuid(request.issue_id),
        request.after_cursor.map(Uuid),
    )
    .await
    .map_err(|error| {
        let error = Error::from_statement(&error, &Constraints::NONE, "issue.files");
        operation::map_error(error.literal(), |key| error.detail(key))
    })?;
    Ok(contract::FilesResult {
        rows: rows
            .into_iter()
            .map(|row| operation::row!(row, contract::FilesRow))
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
