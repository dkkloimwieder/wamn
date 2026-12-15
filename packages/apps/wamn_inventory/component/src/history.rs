use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::data_access::scalar;
use wamn_guest::postgres_statements::{Connection, Uuid};

use crate::exports::wamn_inventory::inventory::history as contract;
use crate::transaction;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_inventory/wamn/inventory_history.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_inventory/wit/inventory_history_operation.rs"
    ));
}

fn page_parameters(request: &contract::HistoryRequest) -> Result<(Option<Uuid>, bool), Error> {
    let newest_first = request.newest_first.unwrap_or(false);
    if newest_first && request.after_cursor.is_some() {
        return Err(Error::invalid("newest_first"));
    }
    if request.after_cursor.is_some() && request.before_cursor.is_some() {
        return Err(Error::invalid("cursor"));
    }
    let previous = newest_first || request.before_cursor.is_some();
    let cursor = request
        .after_cursor
        .as_deref()
        .or(request.before_cursor.as_deref())
        .map(|cursor| scalar::uuid(cursor).map_err(|_| Error::invalid("cursor")))
        .transpose()?;
    Ok((cursor, previous))
}

async fn read(
    connection: &mut Connection,
    request: contract::HistoryRequest,
) -> Result<contract::HistoryResult, Error> {
    let (cursor, previous) = page_parameters(&request)?;
    if let Some(id) = &cursor {
        let validation =
            statement::validate_cursor(connection, request.inventory_id.clone(), id.clone())
                .await
                .map_err(|error| {
                    Error::from_statement(&error, &Constraints::NONE, "inventory.history")
                })?;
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

#[cfg(test)]
mod tests {
    use std::future::Future as _;
    use std::task::{Context, Poll, Waker};

    use super::{Connection, contract, handle, page_parameters};

    const OLDEST_ROW_CURSOR: &str = "01234567-89ab-cdef-0123-456789abcdef";

    fn request(newest_first: Option<bool>) -> contract::HistoryRequest {
        contract::HistoryRequest {
            inventory_id: "INV000001".into(),
            after_cursor: None,
            before_cursor: None,
            newest_first,
        }
    }

    #[test]
    fn history_requests_newest_page_without_cursor() {
        assert_eq!(page_parameters(&request(Some(true))).unwrap(), (None, true));
        for newest_first in [None, Some(false)] {
            assert_eq!(
                page_parameters(&request(newest_first)).unwrap(),
                (None, false)
            );
        }
    }

    #[test]
    fn history_requests_older_page_before_oldest_row() {
        for newest_first in [None, Some(false), Some(true)] {
            let mut request = request(newest_first);
            request.before_cursor = Some(OLDEST_ROW_CURSOR.into());
            let (cursor, previous) = page_parameters(&request).unwrap();
            assert_eq!(cursor.unwrap().0, OLDEST_ROW_CURSOR);
            assert!(previous);
        }
    }

    #[test]
    fn history_rejects_newest_first_with_after_cursor() {
        let mut request = request(Some(true));
        request.after_cursor = Some(OLDEST_ROW_CURSOR.into());
        let mut connection = Connection::new();
        let result = std::pin::pin!(handle(&mut connection, request))
            .poll(&mut Context::from_waker(Waker::noop()));
        let Poll::Ready(Err(contract::HistoryError::InvalidInput(detail))) = result else {
            panic!("history must reject newest_first with after_cursor");
        };
        assert_eq!(detail.field, "newest_first");
    }
}
