use std::fmt::Write as _;

use futures_util::TryStreamExt as _;
use postgres_protocol::escape;
use sqlx::{Connection as _, Statement as _};
use tracing::Instrument as _;

use wamn_event::Causation;
use wamn_postgres::ConnectionGuard;

pub(super) fn causation_sql(run: &Causation) -> sqlx::AssertSqlSafe<String> {
    let json = serde_json::to_string(run).expect("Causation serializes to JSON");
    sqlx::AssertSqlSafe(format!(
        "SELECT pg_catalog.pg_logical_emit_message(true, 'wamn.causation', {}::text)",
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
        Err(error) if statements_completed > 0 => {
            tracing::warn!(%error, "guest database session reset failed");
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

/// Settle the transaction and clear session state before reuse.
pub(super) async fn finish_guest_transaction(
    connection: &mut sqlx::PgConnection,
    mut batch: String,
    statement_timeout_ms: u32,
    statements_completed: &mut usize,
    completion: tracing::Span,
) -> Result<(), sqlx::Error> {
    write!(
        batch,
        "RESET SESSION AUTHORIZATION; RESET ROLE; RESET ALL; \
         SELECT pg_catalog.set_config('statement_timeout', '{statement_timeout_ms}', false); \
         SELECT pg_catalog.pg_advisory_unlock_all(); CLOSE ALL; UNLISTEN *; DISCARD TEMP; DEALLOCATE ALL;",
    )
    .expect("writing the session reset to String cannot fail");
    async {
        let mut results = sqlx::raw_sql(sqlx::AssertSqlSafe(batch)).execute_many(&mut *connection);
        while results.try_next().await?.is_some() {
            *statements_completed += 1;
        }
        Ok::<_, sqlx::Error>(())
    }
    .instrument(completion)
    .await?;
    // Protocol Close also succeeds for names that DEALLOCATE ALL removed.
    connection
        .clear_cached_statements()
        .instrument(tracing::info_span!("wamn.postgres.clear_statement_cache"))
        .await
}
