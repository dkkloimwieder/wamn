use wamn_guest::data_access::error::{Constraints, Error};
use wamn_guest::data_access::scalar;
use wamn_guest::postgres_statements::Uuid;

use crate::exports::wamn_inventory::inventory::current as contract;

use self::statement::QueryConnection;

mod statement {
    #[cfg(test)]
    use super::tests::guest as wamn_guest;

    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_inventory/wamn/inventory_current.rs"
    ));

    pub(super) type QueryConnection = Connection;
}

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/wamn_inventory/wit/inventory_current_operation.rs"
    ));
}

fn uuid_filter(field: &str, value: Option<&str>) -> Result<Option<Uuid>, Error> {
    value
        .map(|value| scalar::uuid(value).map_err(|_| Error::invalid(field)))
        .transpose()
}

async fn read(
    connection: &mut QueryConnection,
    request: contract::CurrentRequest,
) -> Result<contract::CurrentResult, Error> {
    if let contract::CurrentRequest {
        id: Some(id),
        item_id: None,
        facility_id: None,
        location_id: None,
        status_id: None,
        after_cursor: None,
    } = request
    {
        let row = statement::by_id(connection, Some(id))
            .await
            .map_err(|error| {
                Error::from_statement(&error, &Constraints::NONE, "inventory.current")
            })?;
        return Ok(contract::CurrentResult {
            rows: row
                .into_iter()
                .map(|row| operation::row!(row, contract::CurrentRow))
                .collect(),
        });
    }

    let item = uuid_filter("item_id", request.item_id.as_deref())?;
    let facility = uuid_filter("facility_id", request.facility_id.as_deref())?;
    let location = uuid_filter("location_id", request.location_id.as_deref())?;
    if let Some(cursor) = &request.after_cursor {
        let validation = statement::validate_cursor(connection, Some(cursor.clone()))
            .await
            .map_err(|error| {
                Error::from_statement(&error, &Constraints::NONE, "inventory.current")
            })?;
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
    connection: &mut QueryConnection,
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
    QueryConnection::new(),
    handle,
    operation
);

#[cfg(test)]
mod tests {
    use std::future::ready;
    use std::task::{Context, Poll, Waker};

    use ::wamn_guest::postgres_statements::{Rows, SqlValue, StatementError};

    use super::{contract, handle, statement};

    const REQUEST_ID: &str = "test-id";

    pub(super) mod guest {
        /// Substitute only the transport. The generated code still binds and decodes the query.
        pub(in crate::current) mod postgres_statements {
            pub(in crate::current) use super::super::QueryRecorder as Connection;
            pub(in crate::current) use ::wamn_guest::postgres_statements::*;
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Statement {
        ById,
        Current,
        ValidateCursor,
    }

    pub(super) struct QueryRecorder(Vec<Statement>);

    impl QueryRecorder {
        pub(super) fn new() -> Self {
            Self(Vec::new())
        }

        pub(super) fn query(
            &mut self,
            sql: &str,
            params: Vec<SqlValue>,
        ) -> impl Future<Output = Result<Rows, StatementError>> {
            let statement = match sql {
                statement::BY_ID_STATEMENT => {
                    assert!(
                        matches!(<[SqlValue; 1]>::try_from(params), Ok([SqlValue::Text(id)]) if id == REQUEST_ID),
                        "by_id must bind the request ID as its only parameter"
                    );
                    Statement::ById
                }
                statement::CURRENT_STATEMENT => Statement::Current,
                statement::VALIDATE_CURSOR_STATEMENT => Statement::ValidateCursor,
                _ => panic!("unexpected current stock query"),
            };
            let rows = if statement == Statement::ValidateCursor {
                Rows {
                    columns: vec!["invalid_field".into()],
                    rows: vec![vec![SqlValue::Null]],
                }
            } else {
                Rows {
                    columns: Vec::new(),
                    rows: Vec::new(),
                }
            };
            self.0.push(statement);
            ready(Ok(rows))
        }
    }

    #[test]
    fn current_uses_by_id_only_for_an_id_without_filters() {
        fn uuid() -> String {
            "00000000-0000-0000-0000-000000000001".into()
        }

        type ConfigureRequest = fn(&mut contract::CurrentRequest);
        let cases: [(&str, ConfigureRequest, &[Statement]); 7] = [
            ("id only", |_| {}, &[Statement::ById]),
            (
                "no filters",
                |request| request.id = None,
                &[Statement::Current],
            ),
            (
                "item",
                |request| request.item_id = Some(uuid()),
                &[Statement::Current],
            ),
            (
                "facility",
                |request| request.facility_id = Some(uuid()),
                &[Statement::Current],
            ),
            (
                "location",
                |request| request.location_id = Some(uuid()),
                &[Statement::Current],
            ),
            (
                "status",
                |request| request.status_id = Some(1),
                &[Statement::Current],
            ),
            (
                "cursor",
                |request| request.after_cursor = Some("test-cursor".into()),
                &[Statement::ValidateCursor, Statement::Current],
            ),
        ];
        for (case, configure, expected) in cases {
            let mut request = contract::CurrentRequest {
                id: Some(REQUEST_ID.into()),
                item_id: None,
                facility_id: None,
                location_id: None,
                status_id: None,
                after_cursor: None,
            };
            configure(&mut request);
            let mut calls = QueryRecorder::new();
            let result = std::pin::pin!(handle(&mut calls, request))
                .poll(&mut Context::from_waker(Waker::noop()));
            assert!(matches!(result, Poll::Ready(Ok(_))), "{case}");
            assert_eq!(calls.0, expected, "{case}");
        }
    }
}
