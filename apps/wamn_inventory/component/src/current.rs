use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::data_access::scalar;
use wamn_guest::postgres_statements::{Connection, Uuid};

use crate::exports::wamn_inventory::inventory::current as contract;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/wamn/wamn_inventory/wamn/inventory_current.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/wamn/wamn_inventory/wit/inventory_current_operation.rs"
    ));
}

fn uuid_filter(field: &str, value: Option<&str>) -> Result<Option<Uuid>, Error> {
    value
        .map(|value| scalar::uuid(value).map_err(|_| Error::invalid(field)))
        .transpose()
}

async fn read(
    connection: &mut Connection,
    request: contract::CurrentRequest,
) -> Result<contract::CurrentResult, Error> {
    let item = uuid_filter("item_id", request.item_id.as_deref())?;
    let facility = uuid_filter("facility_id", request.facility_id.as_deref())?;
    let location = uuid_filter("location_id", request.location_id.as_deref())?;
    if let Some(cursor) = &request.after_cursor {
        let validation = statement::validate_cursor(connection, Some(cursor.clone()))
            .await
            .map_err(|error| Error::from_statement(&error, &Constraints::NONE, "inventory.current"))?;
        if let Some(field) = validation.invalid_field {
            return Err(Error::invalid(&field));
        }
    }
    let rows = statement::current(
        connection,
        request.id,
        item,
        facility,
        location,
        request.status_id,
        request.after_cursor,
    )
    .await
    .map_err(|error| Error::from_statement(&error, &Constraints::NONE, "inventory.current"))?;
    Ok(contract::CurrentResult {
        rows: rows
            .into_iter()
            .map(|row| operation::row!(row, contract::CurrentRow))
            .collect(),
    })
}

async fn handle(
    connection: &mut Connection,
    request: contract::CurrentRequest,
) -> Result<contract::CurrentResult, contract::CurrentError> {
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
