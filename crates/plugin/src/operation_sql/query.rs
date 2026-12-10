//! Stream query results with bounded buffering and a separate completion result.

use futures_util::{StreamExt as _, TryStreamExt as _};
use tokio::sync::{mpsc, oneshot};
use tokio_postgres::error::Severity;
use tracing::Instrument as _;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_postgres::{GuestConnection, SqlError};

use super::transaction::{SharedTxnState, close_statement_access, restore_connection};
use super::values::{
    PreparedCount, columns_of, decode_row, guest_params, map_query_error, refuse_extra_values,
};
use super::{SqlRows, SqlValue};

const STREAM_BATCH_ROWS: usize = 500;

pub(super) async fn open_stream(
    mut connection: GuestConnection,
    state: SharedTxnState,
    execution: InvocationExecution,
    sql: String,
    params: Vec<SqlValue>,
    statement_span: tracing::Span,
) -> Result<SqlRows, SqlError> {
    let (opened, started) = oneshot::channel();
    let (rows, mut batches) = mpsc::channel(1);
    let (outcome, finished) = oneshot::channel();
    tokio::spawn(async move {
        let mut opened = Some(opened);
        let mut can_rollback = false;
        let result = tokio::select! {
            result = execution.run(async {
                let conn = connection.connection();
                async {
                    let prepared = conn.prepare(&sql, &[])
                        .instrument(tracing::info_span!("wamn.postgres.prepare_statement"))
                        .await
                        .map_err(|error| statement_error(error, &mut can_rollback))?;
                    let columns = columns_of(&prepared);
                    opened.take().expect("a query opens once").send(Ok(columns)).map_err(|_| SqlError::ConnectionUnavailable)?;
                    if params.len() > prepared.params().len() {
                        let refusal = refuse_extra_values(&params, prepared.params())?;
                        // PostgreSQL's refusal of the Bind message leaves a transaction to roll back.
                        can_rollback = true;
                        return Err(refusal);
                    }
                    let values = PreparedCount::new(guest_params(&params), prepared.params().len());
                    // A row stream reports a closed connection if it is polled after its end.
                    let mut stream = std::pin::pin!(conn.client().query_raw(&prepared, values)
                        .await
                        .map_err(|error| statement_error(error, &mut can_rollback))?
                        .fuse());
                    let search_path = conn.search_path();
                    loop {
                        let permit = rows.reserve().await.map_err(|_| SqlError::ConnectionUnavailable)?;
                        let mut batch = Vec::new();
                        for _ in 0..STREAM_BATCH_ROWS {
                            let Some(row) = stream.try_next().await.map_err(|error| statement_error(error, &mut can_rollback))? else { break; };
                            batch.push(decode_row(&row, search_path)?);
                        }
                        if batch.is_empty() { break; }
                        permit.send(batch);
                    }
                    Ok::<_, SqlError>(())
                }
                .instrument(statement_span)
                .await
            }) => result.unwrap_or_else(|| Err(interrupted_sql_error(&execution))),
            () = rows.closed() => Err(SqlError::ConnectionUnavailable),
        };
        // Release the connection before reporting completion.
        if result.is_ok() {
            restore_connection(connection, &state);
        } else {
            close_statement_access(&state, can_rollback.then_some(connection));
        }
        drop(rows);
        if let Some(opened) = opened { let _ = opened.send(result.map(|()| Vec::new())); }
        else { let _ = outcome.send(Ok(result)); }
    }.instrument(tracing::Span::current()));
    let columns = started
        .await
        .map_err(|_| SqlError::ConnectionUnavailable)??;
    Ok(SqlRows {
        columns,
        batches: Box::pin(futures_util::stream::poll_fn(move |context| {
            batches.poll_recv(context)
        })),
        finished: Box::pin(async move {
            finished
                .await
                .unwrap_or(Ok(Err(SqlError::ConnectionUnavailable)))
        }),
    })
}

/// Map a statement error and record whether the host can roll back on its connection.
fn statement_error(error: tokio_postgres::Error, can_rollback: &mut bool) -> SqlError {
    *can_rollback = error
        .as_db_error()
        .is_some_and(|error| error.parsed_severity() == Some(Severity::Error))
        && !stale_statement(&error);
    map_query_error(error)
}

pub(super) fn stale_statement(error: &tokio_postgres::Error) -> bool {
    error
        .code()
        .is_some_and(|code| matches!(code.code(), "26000" | "0A000"))
}

pub(super) fn interrupted_sql_error(execution: &InvocationExecution) -> SqlError {
    if tokio::time::Instant::now() >= execution.deadline() {
        SqlError::StatementTimeout
    } else {
        SqlError::ConnectionUnavailable
    }
}
