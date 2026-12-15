use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{Transaction, Uuid};

use crate::exports::wamn_issue_tracker::issue::add_dependency as contract_add;
use crate::exports::wamn_issue_tracker::issue::remove_dependency as contract_remove;

mod statement_add {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_add_dependency.rs"
    ));
}

mod operation_add {
    use super::contract_add as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_add_dependency_operation.rs"
    ));
}

mod statement_remove {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_remove_dependency.rs"
    ));
}

mod operation_remove {
    use super::contract_remove as contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_remove_dependency_operation.rs"
    ));
}

fn add_error(
    error: &wamn_guest::postgres_statements::StatementError,
) -> contract_add::AddDependencyError {
    if let Some(refusal) = crate::relationship_constraint_refusal(error) {
        return operation_add::map_error(refusal.0, |key| {
            (key == "field")
                .then_some(refusal.1)
                .flatten()
                .map(str::to_owned)
        });
    }
    let error = Error::from_statement(error, &Constraints::NONE, "issue.add_dependency");
    operation_add::map_error(error.literal(), |key| error.detail(key))
}

async fn add(
    transaction: &mut Transaction,
    request: contract_add::AddDependencyRequest,
) -> Result<contract_add::AddDependencyResult, contract_add::AddDependencyError> {
    crate::open::lock_graph(transaction)
        .await
        .map_err(|error| add_error(&error))?;
    let row = statement_add::insert_dependency(
        transaction,
        Uuid(request.blocker_id),
        Uuid(request.blocked_id),
    )
    .await
    .map_err(|error| add_error(&error))?;
    if let Some((field, id)) = row.missing_field.zip(row.missing_id) {
        return Err(contract_add::AddDependencyError::NotFound(
            contract_add::NotFoundDetail { field, id: id.0 },
        ));
    }
    let id = row
        .id
        .ok_or(contract_add::AddDependencyError::DependencyCycle)?;
    Ok(contract_add::AddDependencyResult { id: id.0 })
}

async fn remove(
    transaction: &mut Transaction,
    request: contract_remove::RemoveDependencyRequest,
) -> Result<contract_remove::RemoveDependencyResult, contract_remove::RemoveDependencyError> {
    let row = statement_remove::delete_dependency(
        transaction,
        Uuid(request.blocker_id),
        Uuid(request.blocked_id),
    )
    .await
    .map_err(|error| {
        let error = Error::from_statement(&error, &Constraints::NONE, "issue.remove_dependency");
        operation_remove::map_error(error.literal(), |key| error.detail(key))
    })?;
    let id = row
        .id
        .ok_or(contract_remove::RemoveDependencyError::NotFound(
            contract_remove::NotFoundDetail {
                field: row.target_field,
                id: row.target_id.0,
            },
        ))?;
    Ok(contract_remove::RemoveDependencyResult { id: id.0 })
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
