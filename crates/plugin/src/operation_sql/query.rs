//! Stream query results with bounded buffering and a separate completion result.

use futures_util::TryStreamExt as _;
use sqlx::Statement as _;
use sqlx::postgres::{PgDatabaseError, PgSeverity};
use tokio::sync::{mpsc, oneshot};
use tracing::Instrument as _;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_postgres::{ConnectionGuard, SqlError, map_pg_error};

use super::transaction::{
    SharedTxnState, close_statement_access, keep_statement_fault, restore_connection,
};
use super::values::{PgParam, columns_of, decode_row};
use super::{SqlRows, SqlValue};

const STREAM_BATCH_ROWS: usize = 500;

pub(super) async fn open_stream(
    mut connection: ConnectionGuard,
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
        let mut statement_error = |error: sqlx::Error| {
            can_rollback = error
                .as_database_error()
                .and_then(|error| error.try_downcast_ref::<PgDatabaseError>())
                .is_some_and(|error| error.severity() == PgSeverity::Error)
                && !stale_statement(&error);
            map_pg_error(&error)
        };
        let result = tokio::select! {
            result = execution.run(async {
                let conn = connection.connection();
                async {
                    let prepared = sqlx::Executor::prepare(&mut *conn, sqlx::SqlSafeStr::into_sql_str(sqlx::AssertSqlSafe(sql)))
                        .instrument(tracing::info_span!("wamn.postgres.prepare_statement"))
                        .await
                        .map_err(&mut statement_error)?;
                    let columns = columns_of(&prepared);
                    opened.take().expect("a query opens once").send(Ok(columns)).map_err(|_| SqlError::ConnectionUnavailable)?;
                    let mut query = sqlx::query(prepared.sql().clone());
                    for (index, param) in params.iter().enumerate() {
                        PgParam::prepared(param, &prepared, index).bind_to(&mut query, index)?;
                    }
                    let mut stream = query.fetch(&mut *conn);
                    loop {
                        let permit = rows.reserve().await.map_err(|_| SqlError::ConnectionUnavailable)?;
                        let mut batch = Vec::new();
                        for _ in 0..STREAM_BATCH_ROWS {
                            let Some(row) = stream.try_next().await.map_err(&mut statement_error)? else { break; };
                            batch.push(decode_row(&row)?);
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
        // A guest that stops reading ends its own statement. That is not a failure.
        if let Err(error) = &result
            && !rows.is_closed()
        {
            keep_statement_fault(&state, error);
        }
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

pub(super) fn stale_statement(error: &sqlx::Error) -> bool {
    // The cache counts can agree after SQLx removes a stale statement.
    error
        .as_database_error()
        .is_some_and(|error| matches!(error.code().as_deref(), Some("26000" | "0A000")))
}

pub(super) fn interrupted_sql_error(execution: &InvocationExecution) -> SqlError {
    if tokio::time::Instant::now() >= execution.deadline() {
        SqlError::DeadlineElapsed
    } else {
        SqlError::ConnectionUnavailable
    }
}
