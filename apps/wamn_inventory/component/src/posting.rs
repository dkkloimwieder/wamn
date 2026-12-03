//! Translates inventory posting plans and effects to the authored contracts.

use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::StatementError;

pub(super) fn validate_text<'a>(
    memo: Option<&'a str>,
    inventory_ids: impl IntoIterator<Item = &'a str>,
) -> Result<(), Error> {
    let fields = inventory_ids
        .into_iter()
        .map(|id| (id, "value.line[].inventory_id"))
        .chain(memo.map(|memo| (memo, "value.memo")));
    for (value, field) in fields {
        if value.contains('\0') {
            return Err(Error::invalid(field));
        }
    }
    Ok(())
}

fn statement_error(error: &StatementError, operation: &str) -> Error {
    const CONSTRAINTS: Constraints = Constraints {
        unique: &["inv_trx_number_key"],
        ..Constraints::NONE
    };
    Error::from_statement(error, &CONSTRAINTS, operation)
}

// The bindings have separate request, statement and result types for each route.
macro_rules! posting {
    ($module:ident, $interface:ident, $name:literal, $request:ident, $result:ident, $error:ident, $target:ident $(, $quantity_field:literal)?) => {
        mod $module {
            use serde_json::json;
            use wamn_guest::data_access::error::Error;
            use wamn_guest::postgres_statements::{Json, TimestampTz, Transaction};

            use crate::exports::wamn_inventory::inventory::$interface as contract;
            use crate::generated::data::sequences::inv_trx;

            mod statement {
                include!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../target/wamn/wamn_inventory/wamn/inventory_", $name, ".rs"
                ));
            }

            mod operation {
                use super::contract;
                include!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../target/wamn/wamn_inventory/wit/inventory_", $name, "_operation.rs"
                ));
            }

            fn map_error(error: Error) -> contract::$error {
                operation::map_error(error.literal(), |key| error.detail(key))
            }

            async fn handle(
                transaction: &mut Transaction,
                request: contract::$request,
            ) -> Result<contract::$result, contract::$error> {
                super::validate_text(
                    request.memo.as_deref(),
                    request.line.iter().map(|line| line.inventory_id.as_str()),
                ).map_err(map_error)?;
                $(crate::quantity::validate(
                    request.line.iter().map(|line| line.$target.as_str()),
                    $quantity_field,
                ).map_err(map_error)?;)?
                let statement_error = |error| {
                    map_error(super::statement_error(&error, concat!("inventory.", $name)))
                };
                let lines: Vec<_> = request.line.into_iter().map(|line| {
                    json!({
                        "inventory_id": line.inventory_id,
                        "expected_row_version": line.expected_row_version,
                        stringify!($target): line.$target,
                    })
                }).collect();
                let plan = statement::plan(
                    transaction,
                    Json(json!(lines).to_string()),
                    request.reason_id,
                )
                .await
                .map_err(statement_error)?;
                if let Some(field) = plan.invalid_field {
                    return Err(map_error(Error::invalid(&field)));
                }
                if let Some(id) = plan.stale_id {
                    return Err(contract::$error::StaleRevision(contract::StaleRevisionDetail {
                        id,
                        expected_row_version: plan.expected_row_version.ok_or(contract::$error::InternalError)?,
                        observed_row_version: plan.observed_row_version.ok_or(contract::$error::InternalError)?,
                    }));
                }
                let changes = plan.changes.ok_or(contract::$error::InternalError)?;
                let number = inv_trx::next().await.map_err(statement_error)?;
                let mut posted = statement::post(
                    transaction,
                    number,
                    TimestampTz(request.occurred_at),
                    request.reason_id,
                    request.memo,
                    changes,
                )
                .await
                .map_err(statement_error)?
                .into_iter();
                let mut first = posted.next().ok_or(contract::$error::InternalError)?;
                let transaction_id = std::mem::take(&mut first.transaction_id.0);
                let transaction_number = std::mem::take(&mut first.transaction_number);
                let inventory = std::iter::once(first).chain(posted).map(|row| {
                    contract::ChangedInventory {
                        id: row.id,
                        item_id: row.item_id.0,
                        item_revision_id: row.item_revision_id.map(|id| id.0),
                        location_id: row.location_id.0,
                        type_id: row.type_id,
                        status_id: row.status_id,
                        quantity: row.quantity.0,
                        uom_id: row.uom_id.0,
                        row_version: row.row_version,
                    }
                }).collect();
                Ok(contract::$result { transaction_id, transaction_number, inventory })
            }

            operation::export_operation!(
                crate::Component,
                contract,
                crate::wamn::node::types,
                handle,
                operation
            );
        }
    };
}

posting!(
    adjust,
    adjust,
    "adjust",
    AdjustRequest,
    AdjustResult,
    AdjustError,
    target_quantity,
    "value.line[].target_quantity"
);
posting!(relocate, move_, "move", MoveRequest, MoveResult, MoveError, dst_location_id);
posting!(
    status_change,
    status_change,
    "status_change",
    StatusChangeRequest,
    StatusChangeResult,
    StatusChangeError,
    dst_status_id
);

#[cfg(test)]
mod tests {
    use super::{Error, validate_text};

    #[test]
    fn posting_text_refuses_embedded_nul() {
        assert_eq!(validate_text(Some("Count complete"), ["INV1", "INV2"]), Ok(()));
        assert_eq!(validate_text(None, []), Ok(()));
        assert_eq!(
            validate_text(Some("Move stock"), ["INV1", "INV\0two"]),
            Err(Error::invalid("value.line[].inventory_id"))
        );
        assert_eq!(
            validate_text(Some("Count\0result"), []),
            Err(Error::invalid("value.memo"))
        );
    }
}
