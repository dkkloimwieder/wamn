use std::fmt::Write as _;

use futures_util::TryStreamExt as _;
use postgres_protocol::escape;
use sqlx::Statement as _;
use tracing::Instrument as _;

use wamn_event::{TRANSACTION_MESSAGE, TransactionMessage};
use wamn_postgres::ConnectionGuard;

/// Emit the host caller and suppress the database fallback in this transaction.
pub fn transaction_message_sql(
    identity: &wamn_postgres::SessionIdentity,
    depth: u32,
) -> sqlx::AssertSqlSafe<String> {
    let mut headers = hyper::HeaderMap::new();
    wamn_http::inject_trace_context(&mut headers);
    let header = |name: &str| {
        headers
            .get(name)?
            .to_str()
            .ok()
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let message = TransactionMessage {
        user: identity.user_id,
        app: identity.app.clone(),
        depth,
        traceparent: header("traceparent"),
        tracestate: header("tracestate"),
    };
    let json = serde_json::to_string(&message).expect("transaction metadata serializes to JSON");
    sqlx::AssertSqlSafe(format!(
        "SELECT pg_catalog.pg_logical_emit_message(true, '{TRANSACTION_MESSAGE}', {}::pg_catalog.text), pg_catalog.set_config('wamn.transaction_sent', '1', true)",
        escape::escape_literal(&json)
    ))
}

pub(super) async fn finish_transaction(
    conn: &mut sqlx::PgConnection,
    verb: &str,
) -> Result<(), sqlx::Error> {
    if verb == "COMMIT" {
        let statement =
            sqlx::Executor::prepare(&mut *conn, sqlx::SqlSafeStr::into_sql_str("COMMIT"))
                .instrument(tracing::info_span!("wamn.postgres.prepare_commit"))
                .await?;
        sqlx::query(statement.sql().clone())
            .execute(&mut *conn)
            .instrument(tracing::info_span!("wamn.postgres.commit"))
            .await
            .map(|result| result.rows_affected())
            .map(drop)
    } else {
        sqlx::raw_sql("ROLLBACK")
            .execute(&mut *conn)
            .instrument(tracing::info_span!("wamn.postgres.rollback"))
            .await
            .map(|_| ())
    }
}

pub(super) async fn rollback_guest_transaction(
    mut connection: ConnectionGuard,
    statement_timeout_ms: u32,
) -> Result<(), sqlx::Error> {
    let mut statements_completed = 0;
    let result = finish_guest_transaction(
        connection.connection(),
        "ROLLBACK;".to_owned(),
        statement_timeout_ms,
        &mut statements_completed,
        tracing::info_span!("wamn.postgres.rollback"),
    )
    .await;
    match result {
        Ok(()) => connection.repool(),
        Err(_) if statements_completed >= 1 => {
            tracing::warn!("guest database session reset failed");
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

/// Settle the transaction and reset the session settings in the same batch.
pub(super) async fn finish_guest_transaction(
    connection: &mut sqlx::PgConnection,
    mut batch: String,
    statement_timeout_ms: u32,
    statements_completed: &mut usize,
    completion: tracing::Span,
) -> Result<(), sqlx::Error> {
    write!(
        batch,
        "RESET ALL; \
         SELECT pg_catalog.set_config('statement_timeout', '{statement_timeout_ms}', false);",
    )
    .expect("writing the session reset to String cannot fail");
    async {
        let mut results = sqlx::raw_sql(sqlx::AssertSqlSafe(batch)).fetch_many(connection);
        while let Some(result) = results.try_next().await? {
            if result.is_left() {
                *statements_completed += 1;
            }
        }
        Ok(())
    }
    .instrument(completion)
    .await
}

#[cfg(test)]
#[path = "prepared_statement_tests.rs"]
mod prepared_statement_tests;
