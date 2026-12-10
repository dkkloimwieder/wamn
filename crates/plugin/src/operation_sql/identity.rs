use std::fmt::Write as _;

use futures_util::TryStreamExt as _;
use postgres_protocol::escape;
use sqlx::Statement as _;
use tokio_postgres::{SimpleQueryMessage, SimpleQueryStream};
use tracing::Instrument as _;

use wamn_event::Causation;
use wamn_postgres::{GuestConnection, GuestSession, SqlError, map_guest_error};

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

pub(super) fn check_transaction_sql(xid: &str) -> String {
    format!(
        "SELECT 1 / COALESCE(\
         ((SELECT (wamn_authority.current_identity()).xid) = {}::text::xid8)::integer, 0);",
        escape::escape_literal(xid),
    )
}

/// Roll back the transaction with this ID, or without an ID a transaction that
/// the write-log claim aborted. An aborted transaction refuses the identity
/// test, and nothing in it can commit.
pub(super) async fn rollback_guest_transaction(
    mut connection: GuestConnection,
    xid: Option<&str>,
    statement_timeout_ms: u32,
) -> Result<(), SqlError> {
    let mut batch = xid.map_or_default(check_transaction_sql);
    batch.push_str(" ROLLBACK;");
    let mut statements_completed = 0;
    let completion = tracing::info_span!("wamn.postgres.rollback");
    let result = finish_guest_transaction(
        connection.connection(),
        batch,
        statement_timeout_ms,
        &mut statements_completed,
        completion.clone(),
    )
    .await;
    let (result, rollback_statement) = match result {
        Err(error)
            if xid.is_some()
                && statements_completed == 0
                && error
                    .database()
                    .is_some_and(|error| error.code().code() == "25P02") =>
        {
            // PostgreSQL rejects the identity SELECT in an aborted transaction.
            let result = finish_guest_transaction(
                connection.connection(),
                "ROLLBACK;".to_owned(),
                statement_timeout_ms,
                &mut statements_completed,
                completion,
            )
            .await;
            (result, 1)
        }
        result => (result, 1 + usize::from(xid.is_some())),
    };
    match result {
        Ok(true) => connection.repool(),
        Ok(false) => tracing::warn!("guest database prepared statements changed"),
        Err(_) if statements_completed >= rollback_statement => {
            tracing::warn!("guest database session reset failed");
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Settle the transaction and return whether the reset session can be reused.
pub(super) async fn finish_guest_transaction(
    connection: &mut GuestSession,
    batch: String,
    statement_timeout_ms: u32,
    statements_completed: &mut usize,
    completion: tracing::Span,
) -> Result<bool, GuestFinishError> {
    async {
        send_finish(connection, batch, statement_timeout_ms)
            .await?
            .answer(statements_completed)
            .await
    }
    .instrument(completion)
    .await
}

/// A sent finish batch and the statement count that the host expects after it.
pub(super) struct SentFinish {
    results: SimpleQueryStream,
    cached: usize,
}

/// Queue the finish batch with the session reset. Waits for nothing.
pub(super) async fn send_finish(
    connection: &GuestSession,
    mut batch: String,
    statement_timeout_ms: u32,
) -> Result<SentFinish, GuestFinishError> {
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
    Ok(SentFinish {
        results: connection.client().simple_query_raw(&batch).await?,
        cached: connection.cached_statements_size(),
    })
}

impl SentFinish {
    /// Read the answer and return whether the reset session can be reused.
    pub(super) async fn answer(
        self,
        statements_completed: &mut usize,
    ) -> Result<bool, GuestFinishError> {
        let mut results = std::pin::pin!(self.results);
        let mut guard = None;
        while let Some(result) = results.try_next().await? {
            match result {
                SimpleQueryMessage::CommandComplete(_) => *statements_completed += 1,
                SimpleQueryMessage::Row(row) => guard = Some(row),
                _ => {}
            }
        }
        let guard = guard.ok_or_else(GuestFinishError::missing_reset_row)?;
        let protocol_count = guard
            .try_get(1)?
            .and_then(|text| text.parse::<usize>().ok());
        Ok(guard.try_get(0)? == Some("t") && protocol_count == Some(self.cached))
    }
}

#[derive(Debug)]
pub(super) struct GuestFinishError {
    source: Option<tokio_postgres::Error>,
}

impl std::fmt::Display for GuestFinishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("guest transaction completion failed")
    }
}

impl std::error::Error for GuestFinishError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|source| source as &dyn std::error::Error)
    }
}

impl GuestFinishError {
    fn missing_reset_row() -> Self {
        Self { source: None }
    }

    pub(super) fn database(&self) -> Option<&tokio_postgres::error::DbError> {
        self.source
            .as_ref()
            .and_then(tokio_postgres::Error::as_db_error)
    }
}

impl From<tokio_postgres::Error> for GuestFinishError {
    fn from(source: tokio_postgres::Error) -> Self {
        Self {
            source: Some(source),
        }
    }
}

impl From<GuestFinishError> for SqlError {
    fn from(error: GuestFinishError) -> Self {
        error.source.as_ref().map_or_else(
            || wamn_postgres::map_pg_error(&sqlx::Error::RowNotFound),
            map_guest_error,
        )
    }
}

#[cfg(test)]
#[path = "prepared_statement_tests.rs"]
mod prepared_statement_tests;
