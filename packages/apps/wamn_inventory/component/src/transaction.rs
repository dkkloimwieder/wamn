use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::data_access::scalar;
use wamn_guest::postgres_statements::Connection;

use crate::exports::wamn_inventory::inventory::transaction as contract;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_inventory/wamn/inventory_transaction.rs"
    ));
}

pub(super) mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_inventory/wit/inventory_transaction_operation.rs"
    ));
}

async fn read(
    connection: &mut Connection,
    request: contract::TransactionRequest,
) -> Result<contract::TransactionResult, Error> {
    let id = scalar::uuid(&request.transaction_id).map_err(|_| Error::invalid("transaction_id"))?;
    let effects = statement::effects(connection, id)
        .await
        .map_err(|error| Error::from_statement(&error, &Constraints::NONE, "inventory.transaction"))?;
    Ok(contract::TransactionResult {
        rows: effects
            .into_iter()
            .map(|effect| operation::row!(effect, contract::TransactionRow))
            .collect(),
    })
}

async fn handle(
    connection: &mut Connection,
    request: contract::TransactionRequest,
) -> Result<contract::TransactionResult, contract::TransactionError> {
    read(connection, request)
        .await
        .map_err(|error| operation::map_error(error.literal(), |key| error.detail(key)))
}

operation::export_operation!(
    crate::Component,
    contract,
    crate::wamn::node::types,
    Connection::new(),
    handle,
    operation
);
