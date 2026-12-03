use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::data_access::scalar;
use wamn_guest::postgres_statements::Connection;

use crate::exports::wamn_inventory::inventory::history as contract;
use crate::transaction;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/wamn/wamn_inventory/wamn/inventory_history.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/wamn/wamn_inventory/wit/inventory_history_operation.rs"
    ));
}

async fn read(
    connection: &mut Connection,
    request: contract::HistoryRequest,
) -> Result<contract::HistoryResult, Error> {
    if request.after_cursor.is_some() && request.before_cursor.is_some() {
        return Err(Error::invalid("cursor"));
    }
    let previous = request.before_cursor.is_some();
    let cursor = request
        .after_cursor
        .or(request.before_cursor)
        .map(|cursor| scalar::uuid(&cursor).map_err(|_| Error::invalid("cursor")))
        .transpose()?;
    if let Some(id) = &cursor {
        let validation = statement::validate_cursor(connection, request.inventory_id.clone(), id.clone())
            .await
            .map_err(|error| Error::from_statement(&error, &Constraints::NONE, "inventory.history"))?;
        if let Some(field) = validation.invalid_field {
            return Err(Error::invalid(&field));
        }
    }
    let cursor = cursor.map(|id| id.0);
    let effects = statement::history(connection, request.inventory_id, cursor, previous)
        .await
        .map_err(|error| Error::from_statement(&error, &Constraints::NONE, "inventory.history"))?;
    Ok(contract::HistoryResult {
        rows: effects
            .into_iter()
            .map(|effect| contract::HistoryRow {
                cursor: effect.id.0.clone(),
                effect: transaction::operation::row!(effect, contract::LedgerEffect),
            })
            .collect(),
    })
}

async fn handle(
    connection: &mut Connection,
    request: contract::HistoryRequest,
) -> Result<contract::HistoryResult, contract::HistoryError> {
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
