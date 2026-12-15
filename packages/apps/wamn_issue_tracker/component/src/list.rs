use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::data_access::scalar;
use wamn_guest::postgres_statements::{Connection, Json, StatementError, Uuid};

use crate::exports::wamn_issue_tracker::issue::list as contract;

mod statement {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wamn/issue_list.rs"
    ));
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_issue_tracker/wit/issue_list_operation.rs"
    ));
}

const CURSOR_VERSION: u8 = 1;

fn cursor_prefix(order: contract::ListOrder) -> String {
    let order = match order {
        contract::ListOrder::Manual => "manual",
        contract::ListOrder::Priority => "priority",
    };
    format!("{CURSOR_VERSION}:{order}:")
}

fn encode_cursor(mut id: String, prefix: &str) -> String {
    id.insert_str(0, prefix);
    id
}

fn decode_cursor(cursor: &str, prefix: &str) -> Result<Uuid, Error> {
    cursor
        .strip_prefix(prefix)
        .and_then(|id| scalar::uuid(id).ok())
        .ok_or_else(|| Error::invalid("after_cursor"))
}

fn statement_error(error: &StatementError) -> Error {
    Error::from_statement(error, &Constraints::NONE, "issue.list")
}

fn id_filter(ids: &[i32]) -> Json {
    let values: Vec<_> = ids.iter().map(i32::to_string).collect();
    scalar::json_list(&values)
}

async fn read(
    connection: &mut Connection,
    request: contract::ListRequest,
) -> Result<contract::ListResult, Error> {
    let order = request.order.unwrap_or(contract::ListOrder::Manual);
    let by_priority = matches!(order, contract::ListOrder::Priority);
    let prefix = cursor_prefix(order);
    let after_id = if let Some(cursor) = request.after_cursor {
        let id = decode_cursor(&cursor, &prefix)?;
        let anchor = statement::validate_cursor(connection, id)
            .await
            .map_err(|error| statement_error(&error))?
            .after_id
            .ok_or_else(|| Error::invalid("after_cursor"))?;
        Some(anchor.0)
    } else {
        None
    };
    let rows = statement::list(
        connection,
        request.search,
        id_filter(&request.status_ids),
        id_filter(&request.type_ids),
        id_filter(&request.priority_ids),
        request.app,
        request.assignee_id.map(Uuid),
        request.blocks.map(Uuid),
        request.blocked_by.map(Uuid),
        request.unassigned,
        request.parent_id.map(Uuid),
        request.roots_only,
        request.leaves_only,
        request.ready_to_start,
        request.blocked,
        request.include_closed,
        by_priority,
        after_id,
        request.limit,
    )
    .await
    .map_err(|error| statement_error(&error))?;
    Ok(contract::ListResult {
        rows: rows
            .into_iter()
            .map(|row| {
                let mut row = operation::row!(row, contract::ListRow);
                row.cursor = encode_cursor(row.cursor, &prefix);
                row
            })
            .collect(),
    })
}

async fn handle(
    connection: &mut Connection,
    request: contract::ListRequest,
) -> Result<contract::ListResult, contract::ListError> {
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
    use super::{CURSOR_VERSION, Error, Uuid, cursor_prefix, decode_cursor, encode_cursor};
    use crate::exports::wamn_issue_tracker::issue::list::ListOrder;

    #[test]
    fn tracker_cursor_round_trips_and_refuses_a_different_order_or_version() {
        let id = "01934be8-588e-70b5-875d-1d53378a0c38";
        let manual = cursor_prefix(ListOrder::Manual);
        let priority = cursor_prefix(ListOrder::Priority);
        for (prefix, other_order) in [(&manual, &priority), (&priority, &manual)] {
            let cursor = encode_cursor(id.to_owned(), prefix);
            assert_eq!(decode_cursor(&cursor, prefix), Ok(Uuid(id.to_owned())));
            assert_eq!(
                decode_cursor(&cursor, other_order),
                Err(Error::invalid("after_cursor"))
            );

            let (_, suffix) = cursor.split_once(':').expect("cursor carries a version");
            let other_version = format!("{}:{suffix}", CURSOR_VERSION + 1);
            assert_eq!(
                decode_cursor(&other_version, prefix),
                Err(Error::invalid("after_cursor"))
            );
        }
    }
}
