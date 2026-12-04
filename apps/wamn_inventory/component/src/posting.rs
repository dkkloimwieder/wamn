//! Translates inventory posting plans and effects to the authored contracts.

use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::postgres_statements::StatementError;

const LINE_INVENTORY_ID: &str = "value.line[].inventory_id";
const MERGE_DESTINATION: &str = "value.dst_inventory_id";

pub(super) fn validate_text<'a>(
    memo: Option<&'a str>,
    inventory_ids: impl IntoIterator<Item = &'a str>,
) -> Result<(), Error> {
    let fields = inventory_ids
        .into_iter()
        .map(|id| (id, LINE_INVENTORY_ID))
        .chain(memo.map(|memo| (memo, "value.memo")));
    for (value, field) in fields {
        if value.contains('\0') {
            return Err(Error::invalid(field));
        }
    }
    Ok(())
}

pub(super) fn posting_statement_error(error: &StatementError, operation: &str) -> Error {
    const TRANSACTION_NUMBER_CHECK: &str = "inv_trx_number_check";
    const CONSTRAINTS: Constraints = Constraints {
        unique: &["inv_trx_number_key"],
        check: &[TRANSACTION_NUMBER_CHECK],
        ..Constraints::NONE
    };
    const NEW_IDENTITY_CONSTRAINTS: Constraints = Constraints {
        unique: &["inv_trx_number_key", "inventory_id_pkey"],
        check: &[TRANSACTION_NUMBER_CHECK, "inventory_id_check"],
        ..CONSTRAINTS
    };
    let constraints = if matches!(operation, "inventory.open" | "inventory.split") {
        &NEW_IDENTITY_CONSTRAINTS
    } else {
        &CONSTRAINTS
    };
    Error::from_statement(error, constraints, operation)
}

// The bindings have separate request, statement and result types for each route.
macro_rules! posting_operation {
    ($module:ident, $interface:ident, $name:literal, $request:ident, $result:ident, $error:ident, $plan:item $(, $inventory_number:ident)?) => {
        mod $module {
            use wamn_guest::data_access::error::Error;
            use wamn_guest::postgres_statements::{StatementError, TimestampTz, Transaction};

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

            fn statement_error(error: StatementError) -> contract::$error {
                map_error(super::posting_statement_error(&error, concat!("inventory.", $name)))
            }

            $plan

            async fn handle(
                transaction: &mut Transaction,
                mut request: contract::$request,
            ) -> Result<contract::$result, contract::$error> {
                let plan = plan(transaction, &mut request).await?;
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
                $(let $inventory_number = crate::generated::data::sequences::inventory::next()
                    .await
                    .map_err(statement_error)?;)?
                let mut posted = statement::post(
                    transaction,
                    number,
                    TimestampTz(request.occurred_at),
                    request.reason_id,
                    request.memo,
                    changes,
                    $($inventory_number,)?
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

macro_rules! posting_lines {
    ($module:ident, $interface:ident, $name:literal, $request:ident, $result:ident, $error:ident, $target:ident $(, $quantity_field:literal)?) => {
        posting_operation!(
            $module, $interface, $name, $request, $result, $error,
            async fn plan(
                transaction: &mut Transaction,
                request: &mut contract::$request,
            ) -> Result<statement::PlanRow, contract::$error> {
                use serde_json::json;
                use wamn_guest::postgres_statements::Json;

                super::validate_text(
                    request.memo.as_deref(),
                    request.line.iter().map(|line| line.inventory_id.as_str()),
                ).map_err(map_error)?;
                $(crate::quantity::validate(
                    request.line.iter().map(|line| line.$target.as_str()),
                    $quantity_field,
                ).map_err(map_error)?;)?
                let lines: Vec<_> = request.line.iter().map(|line| {
                    json!({
                        "inventory_id": line.inventory_id,
                        "expected_row_version": line.expected_row_version,
                        stringify!($target): line.$target,
                    })
                }).collect();
                statement::plan(transaction, Json(json!(lines).to_string()), request.reason_id)
                    .await
                    .map_err(statement_error)
            }
        );
    };
}

posting_lines!(
    adjust,
    adjust,
    "adjust",
    AdjustRequest,
    AdjustResult,
    AdjustError,
    target_quantity,
    "value.line[].target_quantity"
);
posting_lines!(relocate, move_, "move", MoveRequest, MoveResult, MoveError, dst_location_id);
posting_lines!(
    status_change,
    status_change,
    "status_change",
    StatusChangeRequest,
    StatusChangeResult,
    StatusChangeError,
    dst_status_id
);

posting_operation!(
    split, split, "split", SplitRequest, SplitResult, SplitError,
    async fn plan(
        transaction: &mut Transaction,
        request: &mut contract::SplitRequest,
    ) -> Result<statement::PlanRow, contract::SplitError> {
        use wamn_guest::postgres_statements::Numeric;

        if request.inventory_id.contains('\0') {
            return Err(map_error(Error::invalid("value.inventory_id")));
        }
        super::validate_text(request.memo.as_deref(), []).map_err(map_error)?;
        statement::plan(
            transaction,
            std::mem::take(&mut request.inventory_id),
            request.expected_row_version,
            Numeric(std::mem::take(&mut request.split_quantity)),
            request.reason_id,
        )
        .await
        .map_err(|error| {
            if matches!(error.sqlstate(), Some("22003" | "22P02")) {
                map_error(Error::invalid("value.split_quantity"))
            } else {
                statement_error(error)
            }
        })
    },
    inventory_number
);

fn validate_merge_selector<'a>(
    destination: &str,
    inventory_ids: impl IntoIterator<Item = &'a str>,
) -> Result<(), Error> {
    let mut seen = std::collections::BTreeSet::new();
    for id in inventory_ids {
        if !seen.insert(id) {
            return Err(Error::invalid(LINE_INVENTORY_ID));
        }
    }
    if !seen.contains(destination) {
        return Err(Error::invalid(MERGE_DESTINATION));
    }
    Ok(())
}

posting_operation!(
    merge, merge, "merge", MergeRequest, MergeResult, MergeError,
    async fn plan(
        transaction: &mut Transaction,
        request: &mut contract::MergeRequest,
    ) -> Result<statement::PlanRow, contract::MergeError> {
        use serde_json::json;
        use wamn_guest::postgres_statements::Json;

        let ids = || request.line.iter().map(|line| line.inventory_id.as_str());
        super::validate_merge_selector(&request.dst_inventory_id, ids()).map_err(map_error)?;
        super::validate_text(request.memo.as_deref(), ids()).map_err(map_error)?;
        let lines: Vec<_> = request.line.iter().map(|line| {
            json!({
                "inventory_id": line.inventory_id,
                "expected_row_version": line.expected_row_version,
            })
        }).collect();
        statement::plan(
            transaction,
            Json(json!(lines).to_string()),
            request.reason_id,
            std::mem::take(&mut request.dst_inventory_id),
        )
        .await
        .map_err(statement_error)
    }
);

#[cfg(test)]
mod tests {
    use super::{Error, validate_merge_selector, validate_text};

    #[test]
    fn merge_destination_must_be_a_participant() {
        assert_eq!(validate_merge_selector("INV2", ["INV1", "INV2", "INV3"]), Ok(()));
        assert_eq!(
            validate_merge_selector("INV3", ["INV1", "INV2"]),
            Err(Error::invalid("value.dst_inventory_id"))
        );
    }

    #[test]
    fn merge_participants_must_be_distinct() {
        for ids in [["INV1", "INV1", "INV2"], ["INV1", "INV2", "INV2"]] {
            assert_eq!(
                validate_merge_selector("INV1", ids),
                Err(Error::invalid("value.line[].inventory_id"))
            );
        }
    }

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
