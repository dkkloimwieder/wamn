use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{Connection, Uuid};

use crate::exports::wamn_issue_tracker::issue::ancestors as contract;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_ancestors.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_ancestors_operation.rs"
    ));
}

async fn handle(
    connection: &mut Connection,
    request: contract::AncestorsRequest,
) -> Result<contract::AncestorsResult, contract::AncestorsError> {
    let rows = statement::ancestors(connection, Uuid(request.id))
        .await
        .map_err(|error| {
            let error = Error::from_statement(&error, &Constraints::NONE, "issue.ancestors");
            operation::map_error(error.literal(), |key| error.detail(key))
        })?;
    Ok(contract::AncestorsResult {
        rows: rows
            .into_iter()
            .map(|row| operation::row!(row, contract::AncestorsRow))
            .collect(),
    })
}

operation::export_operation!(
    crate::Component,
    contract,
    crate::wamn::node::types,
    Connection::new(),
    handle,
    operation
);
