//! PostgreSQL implementation of authorized application database operations.

mod identity;
mod native;
mod query;
mod transaction;
mod values;
mod write_log;

#[cfg(test)]
mod read_position_tests;
#[cfg(test)]
mod setup_batch_tests;
#[cfg(test)]
pub(crate) mod test_pool;

use std::fmt;
use std::sync::Arc;

use futures_util::{future::BoxFuture, stream::BoxStream};
use wamn_event::Causation;
use wamn_identity_protocol::AuthorityClass;
use wamn_package::canonical_name::CanonicalName;

pub use native::{
    administration_transaction, executor_write, prepare_administration,
    run_administration_transaction,
};
use transaction::Setup;
pub(crate) use transaction::{NumberSequenceLock, Transaction};
use values::checkout_pg_error;
pub(super) use wamn_engine::operation::logged::Claim;
use wamn_postgres::{
    BoundIdentity, GuestConnection, SessionIdentity, SqlError, WamnPostgres, prepare_identity,
};
use wamn_registry::{ProjectEnvKey, ProjectId};
use write_log::WriteLog;

/// Values at the application SQL boundary.
#[derive(Debug)]
pub(super) enum SqlValue {
    Null,
    Boolean(bool),
    Int32(i32),
    Int64(i64),
    Float64(f64),
    Text(String),
    Bytes(Vec<u8>),
    Numeric(String),
    Timestamptz(String),
    Json(String),
    Uuid(String),
}

/// The project database selected by the host.
#[derive(Debug, Clone, Copy)]
pub(super) struct DatabaseTarget<'a> {
    pub(super) project: &'a ProjectId,
    pub(super) env: &'a ProjectEnvKey,
}

pub(super) struct ClaimRequest<'a> {
    pub(super) operation: &'a CanonicalName,
    pub(super) key: &'a str,
    pub(super) bytes: &'a [u8],
}

/// When a transaction sends its write-log claim.
pub(super) enum ClaimSend<'a, 'b> {
    /// With the setup batch at begin. The host waits for the claim, and the
    /// flag says whether an error came from the claim.
    AtBegin(&'a ClaimRequest<'b>, &'a mut bool),
    /// With the setup batch before the first statement. [`Transaction::claim_held`]
    /// confirms the claim after the operation ran.
    WithFirstStatement(&'a ClaimRequest<'b>),
}

type RowBatches = BoxStream<'static, Vec<Vec<SqlValue>>>;
type QueryCompletion = BoxFuture<'static, anyhow::Result<Result<(), SqlError>>>;

/// Column names, bounded row batches, and the separate completion result.
pub(super) struct SqlRows {
    pub(super) columns: Vec<String>,
    pub(super) batches: RowBatches,
    pub(super) finished: QueryCompletion,
}

impl fmt::Debug for SqlRows {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqlRows")
            .field("columns", &self.columns)
            .finish_non_exhaustive()
    }
}

/// Whether a failed commit could have changed durable data.
#[derive(Debug)]
pub(super) enum CommitFailure {
    RolledBack(SqlError),
    Uncertain(SqlError),
}

pub(super) async fn begin(
    postgres: &WamnPostgres,
    target: DatabaseTarget<'_>,
    identity: &SessionIdentity,
    read: bool,
    causation: Option<Causation>,
    claim: Option<ClaimSend<'_, '_>>,
) -> Result<(Arc<Transaction>, bool), SqlError> {
    let (connection, policy) = postgres
        .checkout_guest_sql(target.project, target.env)
        .await
        .map_err(checkout_pg_error)?;
    begin_on_connection(
        connection,
        identity,
        read,
        causation,
        policy.statement_timeout_ms,
        claim,
    )
    .await
    .map(|(transaction, claimed)| (Arc::new(transaction), claimed))
}

/// Begin a guest transaction. The flag says whether a claim sent at begin
/// inserted its key.
async fn begin_on_connection(
    connection: GuestConnection,
    identity: &SessionIdentity,
    read: bool,
    causation: Option<Causation>,
    statement_timeout_ms: u32,
    claim: Option<ClaimSend<'_, '_>>,
) -> Result<(Transaction, bool), SqlError> {
    let mut bound = prepare_identity(
        AuthorityClass::GuestSql,
        read,
        &identity.into(),
        statement_timeout_ms,
    )?;
    if let Some(run) = causation {
        bound.append_statement(identity::causation_sql(&run));
    }
    begin_with_batch(
        connection,
        bound,
        identity,
        read,
        statement_timeout_ms,
        claim,
    )
    .await
}

/// Hold the setup batch for the first statement, or send it now with a claim
/// at begin.
async fn begin_with_batch(
    mut connection: GuestConnection,
    bound: BoundIdentity,
    identity: &SessionIdentity,
    read: bool,
    statement_timeout_ms: u32,
    claim: Option<ClaimSend<'_, '_>>,
) -> Result<(Transaction, bool), SqlError> {
    let (request, started) = match claim {
        Some(ClaimSend::AtBegin(request, started)) => (request, started),
        // The first statement sends the setup batch with it.
        held => {
            let last = match held {
                Some(ClaimSend::WithFirstStatement(request)) => {
                    Some(write_log::held_claim_sql(request))
                }
                _ => None,
            };
            let claim = last.is_some();
            let begin = bound.hold_guest(connection.connection(), identity, last);
            return Ok((
                Transaction::new(
                    connection,
                    Setup::Held(begin),
                    claim,
                    statement_timeout_ms,
                    read,
                ),
                false,
            ));
        }
    };
    let mut begin = bound.hold_guest(
        connection.connection(),
        identity,
        Some(write_log::claim_sql(request)),
    );
    let answer = begin.bind(connection.connection(), Some(started)).await?;
    let claimed = answer.returned_row;
    Ok((
        Transaction::new(
            connection,
            Setup::Answered(answer),
            false,
            statement_timeout_ms,
            read,
        ),
        claimed,
    ))
}

pub(crate) async fn claim(
    postgres: &WamnPostgres,
    target: DatabaseTarget<'_>,
    operation: &CanonicalName,
    key: &str,
    request: Vec<u8>,
) -> Result<Claim, SqlError> {
    WriteLog { postgres, target }
        .claim(operation, key, request)
        .await
}

pub(crate) async fn complete(
    postgres: &WamnPostgres,
    target: DatabaseTarget<'_>,
    operation: &CanonicalName,
    key: &str,
    result: String,
) -> Result<(), SqlError> {
    WriteLog { postgres, target }
        .complete(operation, key, result)
        .await
}

pub(crate) async fn release(
    postgres: &WamnPostgres,
    target: DatabaseTarget<'_>,
    operation: &CanonicalName,
    key: &str,
) -> Result<(), SqlError> {
    WriteLog { postgres, target }
        .release_claim(operation, key)
        .await
}
