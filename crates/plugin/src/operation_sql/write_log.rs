//! Operation claims and outcomes in the write log.

use postgres_protocol::escape;
use std::fmt::Write as _;
use tokio_postgres::Row;
use tokio_postgres::error::Severity;
use tokio_postgres::types::ToSql;
use tracing::Instrument as _;

use wamn_engine::invocation_scope::InvocationExecution;
use wamn_postgres::{GuestConnection, SqlError, WamnPostgres, map_guest_error};

use super::identity::{check_transaction_sql, finish_guest_transaction, send_finish};
use super::query::interrupted_sql_error;
use super::transaction::{Transaction, restore_connection, take_begun};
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
fn commit_batch(xid: &str, finish: Option<&[String; 3]>, statement_timeout_ms: u32) -> String {
    let mut batch = check_transaction_sql(xid);
    write!(
        batch,
        " SET LOCAL statement_timeout = '{statement_timeout_ms}ms';",
    )
    .expect("writing the statement timeout to String cannot fail");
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
    batch
}

/// Commit and wait for the answer.
pub(super) async fn commit_transaction(
    mut connection: GuestConnection,
    xid: &str,
    finish: Option<&[String; 3]>,
    statement_timeout_ms: u32,
    execution: &InvocationExecution,
) -> Result<(), CommitFailure> {
    let batch = commit_batch(xid, finish, statement_timeout_ms);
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
            let database = error.database();
            // Until the identity check passes, the guest can have committed.
            let refused =
                database.is_some_and(|error| error.parsed_severity() == Some(Severity::Error));
            return Err(if refused && statements_completed > 0 {
                CommitFailure::RolledBack(error.into())
            } else {
                CommitFailure::Uncertain(error.into())
            });
        }
        None if statements_completed >= commit_statement => drop(connection),
        None => {
            return Err(CommitFailure::Uncertain(interrupted_sql_error(execution)));
        }
    }
    Ok(())
}

/// Send the commit and reset of a read and return before their answer.
/// The connection goes back to the pool only after a good answer by the deadline.
pub(super) async fn send_read_commit(
    mut connection: GuestConnection,
    xid: &str,
    statement_timeout_ms: u32,
    deadline: tokio::time::Instant,
) -> Result<(), CommitFailure> {
    let completion = tracing::info_span!("wamn.postgres.commit", write_log.result = false);
    let sent = send_finish(
        connection.connection(),
        commit_batch(xid, None, statement_timeout_ms),
        statement_timeout_ms,
    )
    .instrument(completion.clone())
    .await
    .map_err(|error| CommitFailure::Uncertain(error.into()))?;
    tokio::spawn(
        async move {
            let mut statements_completed = 0;
            match tokio::time::timeout_at(deadline, sent.answer(&mut statements_completed)).await {
                Ok(Ok(true)) => connection.repool(),
                Ok(Ok(false)) => tracing::warn!("guest database prepared statements changed"),
                Ok(Err(error)) => tracing::warn!(
                    sqlstate = error.database().map_or("", |error| error.code().code()),
                    "guest database read commit or session reset failed"
                ),
                Err(_) => tracing::warn!("guest database read commit passed its deadline"),
            }
        }
        .instrument(completion),
    );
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

pub(super) fn claim_sql(request: &super::ClaimRequest<'_>) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(format!(
        "INSERT INTO platform.write_log (operation, idempotency_key, request) \
         VALUES ({}::pg_catalog.text, {}::pg_catalog.text, pg_catalog.decode({}, 'hex')) \
         ON CONFLICT (operation, idempotency_key) DO NOTHING RETURNING idempotency_key",
        escape::escape_literal(log_operation(request.operation)),
        escape::escape_literal(request.key),
        escape::escape_literal(&hex::encode(request.bytes)),
    ))
}

/// The claim held with the setup batch until the first statement. When a
/// committed claim holds the key, it fails the batch with a division by zero,
/// the way the commit batch fails when its update changes no row.
pub(super) fn held_claim_sql(request: &super::ClaimRequest<'_>) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(format!(
        "WITH claimed AS ({}) \
         SELECT 1 OPERATOR(pg_catalog./) pg_catalog.count(*)::pg_catalog.int4 FROM claimed",
        claim_sql(request).0,
    ))
}

/// Test whether a held claim found its key taken.
pub(super) fn claim_taken(error: &SqlError) -> bool {
    matches!(error, SqlError::QueryError((code, _)) if code == "22012")
}

type LogParams<'a> = &'a [&'a (dyn ToSql + Sync)];
type LogSpan = fn() -> tracing::Span;

enum ClaimConnection<'a> {
    Transaction(&'a Transaction),
    Autocommit(&'a WriteLog<'a>),
}

impl ClaimConnection<'_> {
    async fn query(
        &self,
        sql: &str,
        params: LogParams<'_>,
        span: LogSpan,
    ) -> Result<Vec<Row>, SqlError> {
        match self {
            Self::Transaction(transaction) => transaction.log_statement(sql, params, span).await,
            Self::Autocommit(log) => log.statement(sql, params, span).await,
        }
    }
}

enum ClaimStep {
    Insert,
    Read,
}

/// Claim opaque request bytes on either the operation transaction or an autocommit connection.
async fn claim_with(
    operation: &wamn_package::canonical_name::CanonicalName,
    key: &str,
    request: &[u8],
    mut step: ClaimStep,
    connection: ClaimConnection<'_>,
) -> Result<Claim, SqlError> {
    let operation = log_operation(operation);
    loop {
        if matches!(step, ClaimStep::Insert)
            && !connection
                .query(CLAIM_SQL, &[&operation, &key, &request], || {
                    tracing::info_span!("wamn.postgres.write_log.claim")
                })
                .await?
                .is_empty()
        {
            return Ok(Claim::New);
        }
        let rows = connection
            .query(READ_SQL, &[&operation, &key], || {
                tracing::info_span!("wamn.postgres.write_log.read")
            })
            .await?;
        let Some(row) = rows.first() else {
            // Retention or a refused call can remove the conflicting claim.
            step = ClaimStep::Insert;
            continue;
        };
        let stored: &[u8] = row.get(0);
        if stored != request {
            return Ok(Claim::Conflict);
        }
        return Ok(match row.get::<_, Option<String>>(1) {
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

impl Transaction {
    pub(crate) async fn read_claim(
        &self,
        request: &super::ClaimRequest<'_>,
    ) -> Result<Claim, SqlError> {
        claim_with(
            request.operation,
            request.key,
            request.bytes,
            ClaimStep::Read,
            ClaimConnection::Transaction(self),
        )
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
    async fn log_statement(
        &self,
        sql: &str,
        params: LogParams<'_>,
        span: LogSpan,
    ) -> Result<Vec<Row>, SqlError> {
        let state = &self.state;
        let mut connection = take_begun(state).await?;
        let result = log_query(&mut connection, sql, params)
            .instrument(span())
            .await;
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
        claim_with(
            operation,
            key,
            &request,
            ClaimStep::Insert,
            ClaimConnection::Autocommit(self),
        )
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
        let rows = self
            .statement(
                FINISH_SQL,
                &[&log_operation(operation), &key, &result],
                || tracing::info_span!("wamn.postgres.write_log.record_result"),
            )
            .await?;
        Ok(!rows.is_empty())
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
            .statement(RELEASE_SQL, &[&log_operation(operation), &key], || {
                tracing::info_span!("wamn.postgres.write_log.release")
            })
            .await?;
        Ok(!rows.is_empty())
    }

    /// Run one write log statement alone, so it commits at once.
    async fn statement(
        &self,
        sql: &str,
        params: LogParams<'_>,
        span: LogSpan,
    ) -> Result<Vec<Row>, SqlError> {
        let (mut connection, _pool) = self
            .postgres
            .checkout_guest_sql(self.target.project, self.target.env)
            .await
            .map_err(checkout_pg_error)?;
        let rows = log_query(&mut connection, sql, params)
            .instrument(span())
            .await?;
        connection.repool();
        Ok(rows)
    }
}

async fn log_query(
    connection: &mut GuestConnection,
    sql: &str,
    params: LogParams<'_>,
) -> Result<Vec<Row>, SqlError> {
    let session = connection.connection();
    let result = async {
        let statement = session.prepare(sql, &[]).await?;
        session.client().query(&statement, params).await
    }
    .await;
    result.map_err(|error| map_guest_error(&error))
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, sync::Arc};

    use anyhow::Context as _;
    use wamn_app::ingress::{AuthenticatedCaller, CredentialType};
    use wamn_authentication::authorization::Authorization;
    use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
    use wamn_postgres::{ResolvedCredential, SessionIdentity, WamnPostgres};
    use wamn_routes::host_wire::NumberCounterSetRequest;
    use wamn_routes::{HostOperation, HostRouteSet};
    use wamn_test_infrastructure::{database, identity};

    use crate::number_counter::{NumberSet, NumberSetErrorType, set_number};
    use crate::{OperationHost, PgError};

    use super::super::test_pool::{LocalGuestCredential, TestGuestPool};
    use super::super::{ClaimRequest, begin_on_connection};
    use super::{Claim, ClaimConnection, ClaimStep, claim_with};

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn claim_wait_in_begin_returns_statement_timeout() -> anyhow::Result<()> {
        let project = database::project().await?;
        let principal =
            identity::platform_principal_id(&mut project.admin().await?, "wamn:provisioning")
                .await?;
        let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
        let pool = TestGuestPool::new(&project)?;
        let project_env = wamn_registry::name::project_database_key(&project.database)
            .context("the test database name includes its project coordinates")?;
        let (attachment_id, attachment) = HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == HostOperation::NumberCounterSet)
            .context("the number counter set route is registered")?;
        let operation = attachment.operation.clone().into();
        let set = NumberCounterSetRequest {
            app: "widget".parse()?,
            sequence: "sequence".into(),
            counter: "counter".into(),
            key: String::new(),
            value: 1,
        };
        let caller = AuthenticatedCaller::new(
            attachment_id.clone(),
            principal,
            CredentialType::Session,
            false,
            [attachment.reference.clone()].into(),
            None,
        );
        let credential = LocalGuestCredential(ResolvedCredential {
            database_url: login.into(),
            guest_pool_max_size: 1,
            platform_pool_max_size: 1,
            wait_timeout_ms: 5000,
            statement_timeout_ms: 1000,
        });
        let pools = Arc::new(WamnPostgres::with_provider(Arc::new(credential)));
        let authorization = Arc::new(Authorization::new(Arc::clone(&pools)));
        let host = OperationHost::new(
            pools,
            authorization,
            wamn_engine::engine::MEMORY_CAP_BYTES as u64,
            Arc::new(wamn_blobstore::client::ObjectStorage::default()),
        );
        let identity = SessionIdentity {
            user_id: Some(principal),
            app: Some(set.app.clone()),
            ..SessionIdentity::default()
        };
        let request = ClaimRequest {
            operation: &operation,
            key: "quote' and backslash\\",
            bytes: &[0, 0xff],
        };
        let (holder, _) =
            begin_on_connection(pool.acquire().await?, &identity, false, None, 5000, None).await?;
        let claim = claim_with(
            request.operation,
            request.key,
            request.bytes,
            ClaimStep::Insert,
            ClaimConnection::Transaction(&holder),
        )
        .await?;
        assert!(matches!(claim, Claim::New));

        let error = set_number(
            &host,
            &project_env.triple().project,
            &project_env,
            caller,
            &attachment.operation,
            request.key,
            NumberSet::Counter(&set),
        )
        .await
        .expect_err("an open claim makes the number set wait until its statement times out");
        let cause = error
            .source()
            .and_then(|source| source.downcast_ref::<PgError>());
        assert!(
            matches!(cause, Some(PgError::StatementTimeout)),
            "unexpected cause for the number set error: {error}"
        );
        assert!(
            matches!(error.error_type(), NumberSetErrorType::ClaimRequest),
            "unexpected number set error: {error}"
        );
        holder.rollback().await?;
        Ok(())
    }
}
