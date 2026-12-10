use std::fmt::Write as _;

use futures_util::TryStreamExt as _;
use postgres_protocol::escape;
use sqlx::{Connection as _, Either, Row as _, Statement as _};
use tracing::Instrument as _;

use wamn_event::Causation;
use wamn_postgres::ConnectionGuard;

pub(super) fn causation_sql(run: &Causation) -> sqlx::AssertSqlSafe<String> {
    let json = serde_json::to_string(run).expect("Causation serializes to JSON");
    sqlx::AssertSqlSafe(format!(
        "SELECT pg_catalog.pg_logical_emit_message(true, 'wamn.causation', {}::pg_catalog.text)",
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
        Ok(true) => connection.repool(),
        Ok(false) => tracing::warn!("guest database prepared statements changed"),
        Err(_) if statements_completed >= 1 => {
            tracing::warn!("guest database session reset failed");
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

/// Settle the transaction and return whether the reset session can be reused.
pub(super) async fn finish_guest_transaction(
    connection: &mut sqlx::PgConnection,
    mut batch: String,
    statement_timeout_ms: u32,
    statements_completed: &mut usize,
    completion: tracing::Span,
) -> Result<bool, sqlx::Error> {
    write!(
        batch,
        "RESET SESSION AUTHORIZATION; RESET ROLE; RESET ALL; \
         SELECT pg_catalog.set_config('statement_timeout', '{statement_timeout_ms}', false); \
         SELECT pg_catalog.pg_advisory_unlock_all(); CLOSE ALL; UNLISTEN *; DISCARD TEMP;",
    )
    .expect("writing the session reset to String cannot fail");
    batch.push_str(
        "SELECT count(*) FILTER (WHERE from_sql) = 0, count(*) FILTER (WHERE NOT from_sql) \
         FROM pg_catalog.pg_prepared_statements;",
    );
    let cached = connection.cached_statements_size();
    async {
        let mut results = sqlx::raw_sql(sqlx::AssertSqlSafe(batch)).fetch_many(connection);
        let mut guard = None;
        while let Some(result) = results.try_next().await? {
            match result {
                Either::Left(_) => *statements_completed += 1,
                Either::Right(row) => guard = Some(row),
            }
        }
        let guard = guard.ok_or(sqlx::Error::RowNotFound)?;
        let protocol_count: i64 = guard.try_get(1)?;
        Ok(guard.try_get::<bool, _>(0)? && usize::try_from(protocol_count) == Ok(cached))
    }
    .instrument(completion)
    .await
}

#[cfg(test)]
#[path = "prepared_statement_tests.rs"]
mod prepared_statement_tests;
