use std::collections::HashSet;

use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::{Numeric, StatementError, TimestampTz, Transaction, Uuid};

use crate::exports::wamn_inventory::inventory::open as contract;
use crate::generated::data::sequences::{inv_trx, inventory};

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/wamn/wamn_inventory/wamn/inventory_open.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/wamn/wamn_inventory/wit/inventory_open_operation.rs"
    ));
}

fn validate_lines(lines: &[contract::OpenLine]) -> Result<(), Error> {
    let mut seen = HashSet::with_capacity(lines.len());
    for line in lines {
        let fields = (
            line.item_id.as_str(),
            line.item_revision_id.as_deref(),
            line.location_id.as_str(),
            line.type_id,
            line.status_id,
            line.quantity.as_str(),
        );
        if !seen.insert(fields) {
            return Err(Error::invalid("value.line"));
        }
    }
    Ok(())
}

fn statement_error(error: &StatementError) -> Error {
    Error::from_statement(error, &Constraints::NONE, "inventory.open")
}

fn opened_inventory(row: statement::AddLineRow) -> Result<contract::OpenedInventory, Error> {
    if let Some(field) = row.invalid_field {
        return Err(Error::invalid(&field));
    }
    Ok(contract::OpenedInventory {
        id: row.id.ok_or_else(Error::internal)?,
        item_id: row.item_id.ok_or_else(Error::internal)?.0,
        item_revision_id: row.item_revision_id.map(|id| id.0),
        location_id: row.location_id.ok_or_else(Error::internal)?.0,
        type_id: row.type_id.ok_or_else(Error::internal)?,
        status_id: row.status_id.ok_or_else(Error::internal)?,
        quantity: row.quantity.ok_or_else(Error::internal)?.0,
        uom_id: row.uom_id.ok_or_else(Error::internal)?.0,
        row_version: row.row_version.ok_or_else(Error::internal)?,
    })
}

async fn post(
    transaction: &mut Transaction,
    request: contract::OpenRequest,
) -> Result<contract::OpenResult, Error> {
    validate_lines(&request.line)?;
    let number = inv_trx::next()
        .await
        .map_err(|error| statement_error(&error))?;
    let header = statement::add_header(
        transaction,
        number,
        TimestampTz(request.occurred_at),
        request.reason_id,
        request.memo,
    )
    .await
    .map_err(|error| statement_error(&error))?
    .ok_or_else(|| Error::invalid("value.reason_id"))?;

    let mut opened = Vec::with_capacity(request.line.len());
    for (line_number, line) in (1..).zip(request.line) {
        let number = inventory::next()
            .await
            .map_err(|error| statement_error(&error))?;
        let row = statement::add_line(
            transaction,
            number,
            Uuid(line.item_id),
            line.item_revision_id.map(Uuid),
            Uuid(line.location_id),
            line.type_id,
            line.status_id,
            Numeric(line.quantity),
            header.id.clone(),
            line_number,
        )
        .await
        .map_err(|error| statement_error(&error))?;
        opened.push(opened_inventory(row)?);
    }

    Ok(contract::OpenResult {
        transaction_id: header.id.0,
        transaction_number: header.number,
        inventory: opened,
    })
}

async fn handle(
    transaction: &mut Transaction,
    request: contract::OpenRequest,
) -> Result<contract::OpenResult, contract::OpenError> {
    post(transaction, request)
        .await
        .map_err(|error| operation::map_error(error.literal(), |key| error.detail(key)))
}

operation::export_operation!(
    crate::Component,
    contract,
    crate::wamn::node::types,
    handle,
    operation
);

#[cfg(test)]
mod tests {
    use super::{contract, operation, validate_lines};

    fn line(quantity: &str) -> contract::OpenLine {
        contract::OpenLine {
            item_id: "01234567-89ab-cdef-0123-456789abcdef".to_owned(),
            item_revision_id: None,
            location_id: "01234567-89ab-cdef-0123-456789abcdee".to_owned(),
            type_id: 1,
            status_id: 1,
            quantity: quantity.to_owned(),
        }
    }

    fn request(lines: Vec<contract::OpenLine>) -> contract::OpenRequest {
        contract::OpenRequest {
            idempotency_key: "open".to_owned(),
            occurred_at: "2026-12-02T08:00:00Z".to_owned(),
            reason_id: 1,
            memo: None,
            line: lines,
        }
    }

    #[test]
    fn open_canonicalizes_decimal_quantities() {
        let mut input = request(vec![line("001.250")]);
        operation::normalize(&mut input).unwrap();
        assert_eq!(input.line[0].quantity, "1.250");

        for quantity in ["1e3", "NaN", "Infinity"] {
            input.line[0].quantity = quantity.to_owned();
            let error = operation::normalize(&mut input).unwrap_err();
            assert_eq!(error.field, "value.line[].quantity");
        }
    }

    #[test]
    fn open_refuses_repeated_canonical_lines() {
        let mut input = request(vec![line("001.25"), line("1.25")]);
        operation::normalize(&mut input).unwrap();
        let error = validate_lines(&input.line).unwrap_err();
        assert_eq!(error.literal(), "invalid_input");
        assert_eq!(error.detail("field").as_deref(), Some("value.line"));

        input.line[1].quantity = "2.25".to_owned();
        assert!(validate_lines(&input.line).is_ok());
    }
}
