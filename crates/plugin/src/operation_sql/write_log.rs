//! Operation claims and outcomes in the write log.

use postgres_protocol::escape;
use sqlx::Row as _;
use sqlx::postgres::{PgDatabaseError, PgRow as Row, PgSeverity};
use std::fmt::Write as _;
use tracing::Instrument as _;

use wamn_engine::invocation_scope::InvocationExecution;
use wamn_postgres::{ConnectionGuard, SqlError, WamnPostgres, map_pg_error};

use super::identity::finish_guest_transaction;
use super::query::interrupted_sql_error;
use super::transaction::{Transaction, restore_connection, take_conn};
use super::values::checkout_pg_error;
use super::{Claim, CommitFailure, DatabaseTarget};

// Autocommit can borrow any guest connection. These statements qualify all
// relations, casts, operators and functions whose names use the search path.

/// Insert the claim of one key, or nothing when a committed row holds the key.
///
/// An uncommitted row of another transaction makes this insert wait until that
/// transaction ends. A commit makes it return no row, and a rollback lets it
/// insert.
const CLAIM_SQL: &str = "INSERT INTO platform.write_log (operation, idempotency_key, request) \
     VALUES ($1::pg_catalog.text, $2::pg_catalog.text, $3::pg_catalog.bytea) \
     ON CONFLICT (operation, idempotency_key) DO NOTHING \
     RETURNING idempotency_key";

/// Read the request and the result that a committed claim of one key holds.
const READ_SQL: &str = "SELECT request, result, \
     EXTRACT(EPOCH FROM (pg_catalog.clock_timestamp() OPERATOR(pg_catalog.-) created_at))::pg_catalog.float8 \
     FROM platform.write_log WHERE operation OPERATOR(pg_catalog.=) $1::pg_catalog.text \
     AND idempotency_key OPERATOR(pg_catalog.=) $2::pg_catalog.text";

/// Store the result in a claim that has none.
const FINISH_SQL: &str = "UPDATE platform.write_log SET result = $3::pg_catalog.text \
     WHERE operation OPERATOR(pg_catalog.=) $1::pg_catalog.text \
     AND idempotency_key OPERATOR(pg_catalog.=) $2::pg_catalog.text AND result IS NULL \
     RETURNING idempotency_key";

/// Check identity, finish the claim, and commit in one batch.
pub(super) async fn commit_transaction(
    mut connection: ConnectionGuard,
    xid: &str,
    finish: Option<&[String; 3]>,
    statement_timeout_ms: u32,
    execution: &InvocationExecution,
) -> Result<(), CommitFailure> {
    let mut batch = format!(
        "SELECT 1 / COALESCE(\
         ((SELECT (wamn_authority.current_identity()).xid) = {}::text::xid8)::integer, 0); \
         SET LOCAL statement_timeout = '{statement_timeout_ms}ms';",
        escape::escape_literal(xid),
    );
    if let Some([operation, key, output]) = finish {
        write!(
            batch,
            "WITH finished AS (UPDATE platform.write_log SET result = {}::text \
             WHERE operation = {}::text AND idempotency_key = {}::text AND result IS NULL \
             RETURNING idempotency_key) SELECT 1 / count(*)::integer FROM finished;",
            escape::escape_literal(output),
            escape::escape_literal(operation),
            escape::escape_literal(key),
        )
        .expect("writing write log completion to String cannot fail");
    }
    batch.push_str("COMMIT;");
    let commit_statement = 3 + usize::from(finish.is_some());
    let mut statements_completed = 0;
    let result = execution
        .run(finish_guest_transaction(
            connection.connection(),
            batch,
            statement_timeout_ms,
            &mut statements_completed,
            tracing::info_span!("wamn.postgres.commit", write_log.result = finish.is_some()),
        ))
        .await;
    match result {
        Some(Ok(true)) => connection.repool(),
        Some(Ok(false)) => tracing::warn!("guest database prepared statements changed"),
        Some(Err(_)) if statements_completed >= commit_statement => {
            tracing::warn!("guest database session reset failed");
        }
        Some(Err(error)) => {
            let database = error
                .as_database_error()
                .and_then(|error| error.try_downcast_ref::<PgDatabaseError>());
            // Until the identity check passes, the guest can have committed.
            let refused = database.is_some_and(|error| error.severity() == PgSeverity::Error);
            return Err(if refused && statements_completed > 0 {
                CommitFailure::RolledBack(map_pg_error(&error))
            } else {
                CommitFailure::Uncertain(map_pg_error(&error))
            });
        }
        None if statements_completed >= commit_statement => drop(connection),
        None => {
            return Err(CommitFailure::Uncertain(interrupted_sql_error(execution)));
        }
    }
    Ok(())
}

/// Free the key of a two-step claim whose request element was refused.
const RELEASE_SQL: &str = "DELETE FROM platform.write_log \
     WHERE operation OPERATOR(pg_catalog.=) $1::pg_catalog.text \
     AND idempotency_key OPERATOR(pg_catalog.=) $2::pg_catalog.text AND result IS NULL \
     RETURNING idempotency_key";

/// The write log operation of one operation: the operation without its
/// `@version`.
fn log_operation(operation: &wamn_package::canonical_name::CanonicalName) -> &str {
    operation
        .as_str()
        .split_once('@')
        .map_or(operation.as_str(), |(operation, _)| operation)
}

type LogQuery = sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments>;
type LogSpan = fn() -> tracing::Span;

/// Claim opaque request bytes on either the operation transaction or an autocommit connection.
async fn claim_with<F, Fut>(
    operation: &wamn_package::canonical_name::CanonicalName,
    key: &str,
    request: Vec<u8>,
    run: F,
) -> Result<Claim, SqlError>
where
    F: Fn(LogQuery, LogSpan) -> Fut,
    Fut: Future<Output = Result<Vec<Row>, SqlError>>,
{
    let operation = log_operation(operation);
    loop {
        let insert = sqlx::query(CLAIM_SQL)
            .bind(operation)
            .bind(key)
            .bind(request.as_slice());
        if !run(insert, || {
            tracing::info_span!("wamn.postgres.write_log.claim")
        })
        .await?
        .is_empty()
        {
            return Ok(Claim::New);
        }
        let rows = run(sqlx::query(READ_SQL).bind(operation).bind(key), || {
            tracing::info_span!("wamn.postgres.write_log.read")
        })
        .await?;
        let Some(row) = rows.first() else {
            // Retention or a refused call can remove the conflicting claim.
            continue;
        };
        let stored: &[u8] = row.get(0);
        if stored != request.as_slice() {
            return Ok(Claim::Conflict);
        }
        return Ok(match row.get::<Option<String>, _>(1) {
            Some(result) => Claim::Finished(result),
            None => unfinished(row.get(2)),
        });
    }
}

/// Allow five seconds for database clock adjustments relative to the host's monotonic clock.
const CLAIM_CLOCK_SKEW: std::time::Duration = std::time::Duration::from_secs(5);

fn unfinished(age_seconds: f64) -> Claim {
    if age_seconds > (wamn_app::MAX_HOST_CALL_DURATION + CLAIM_CLOCK_SKEW).as_secs_f64() {
        Claim::OutcomeUnknown
    } else {
        Claim::InProgress
    }
}

/// Return whether completing the claim changed an open record.
async fn complete_with<F, Fut>(
    operation: &wamn_package::canonical_name::CanonicalName,
    key: &str,
    result: String,
    run: F,
) -> Result<bool, SqlError>
where
    F: Fn(LogQuery, LogSpan) -> Fut,
    Fut: Future<Output = Result<Vec<Row>, SqlError>>,
{
    let rows = run(
        sqlx::query(FINISH_SQL)
            .bind(log_operation(operation))
            .bind(key)
            .bind(result),
        || tracing::info_span!("wamn.postgres.write_log.record_result"),
    )
    .await?;
    Ok(!rows.is_empty())
}

impl Transaction {
    pub(super) async fn claim_request(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
        request: Vec<u8>,
    ) -> Result<Claim, SqlError> {
        claim_with(operation, key, request, |query, span| {
            self.log_statement(query, span)
        })
        .await
    }

    pub(super) fn stage_result(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
        result: String,
    ) {
        *self
            .finish
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some([log_operation(operation).to_owned(), key.to_owned(), result]);
    }

    /// Run one write log statement on this transaction's connection.
    async fn log_statement(&self, query: LogQuery, span: LogSpan) -> Result<Vec<Row>, SqlError> {
        let state = &self.state;
        let mut connection = ConnectionGuard::new(take_conn(state)?);
        let result = query
            .fetch_all(connection.connection())
            .instrument(span())
            .await
            .map_err(|error| map_pg_error(&error));
        match result {
            Ok(rows) => {
                restore_connection(connection, state);
                Ok(rows)
            }
            Err(error) => {
                // A failed statement aborts the transaction, so its connection
                // goes: the owner's commit then refuses, and nothing commits.
                if let Ok(mut transaction) = state.lock() {
                    transaction.finished = true;
                }
                drop(connection);
                Err(error)
            }
        }
    }
}

/// Autocommit statements for requests without an operation transaction.
pub(super) struct WriteLog<'a> {
    pub(super) postgres: &'a WamnPostgres,
    pub(super) target: DatabaseTarget<'a>,
}

fn require_open_claim(changed: bool) -> Result<(), SqlError> {
    if changed {
        Ok(())
    } else {
        Err(SqlError::QueryError((
            "P0002".to_owned(),
            "claim is not open".to_owned(),
        )))
    }
}

impl WriteLog<'_> {
    /// Commit a claim before a call that has external effects.
    pub(super) async fn claim(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
        request: Vec<u8>,
    ) -> Result<Claim, SqlError> {
        claim_with(operation, key, request, |query, span| {
            self.statement(query, span)
        })
        .await
    }

    /// Record late completion without changing an already completed outcome.
    pub(super) async fn complete(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
        result: String,
    ) -> Result<(), SqlError> {
        let changed = self.complete_claim(operation, key, result).await?;
        require_open_claim(changed)
    }

    async fn complete_claim(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
        result: String,
    ) -> Result<bool, SqlError> {
        complete_with(operation, key, result, |query, span| {
            self.statement(query, span)
        })
        .await
    }

    /// Release a refused external claim without recording a result.
    pub(super) async fn release_claim(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
    ) -> Result<(), SqlError> {
        let changed = self.release_open_claim(operation, key).await?;
        require_open_claim(changed)
    }

    async fn release_open_claim(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
    ) -> Result<bool, SqlError> {
        let rows = self
            .statement(
                sqlx::query(RELEASE_SQL)
                    .bind(log_operation(operation))
                    .bind(key),
                || tracing::info_span!("wamn.postgres.write_log.release"),
            )
            .await?;
        Ok(!rows.is_empty())
    }

    /// Run one write log statement alone, so it commits at once.
    async fn statement(&self, query: LogQuery, span: LogSpan) -> Result<Vec<Row>, SqlError> {
        let (mut connection, _pool) = self
            .postgres
            .checkout_guest(self.target.project, self.target.env)
            .await
            .map_err(checkout_pg_error)?;
        let result = query.fetch_all(&mut *connection).instrument(span()).await;
        match result {
            Ok(rows) => Ok(rows),
            Err(error) => {
                self.postgres.destroy(connection);
                Err(map_pg_error(&error))
            }
        }
    }
}
