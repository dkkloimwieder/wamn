//! Connection ownership and completion for an operation transaction.

use std::fmt;
use std::sync::{Arc, Mutex};

use tokio_postgres::types::Type;
use tracing::Instrument as _;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_package::canonical_name::CanonicalName;
use wamn_postgres::{
    BeginAnswer, GuestBegin, GuestConnection, SqlError, guest_connection_lost, map_guest_error,
};
use wamn_registry::AppName;

use super::query::{open_stream, stale_statement};
use super::{CommitFailure, SqlRows, SqlValue};

#[derive(Debug, Clone, Copy)]
pub(crate) enum NumberSequenceLock {
    Shared,
    Exclusive,
}

#[derive(Debug)]
pub(super) struct TxnState {
    // A finished handle can keep its connection for host rollback.
    conn: Option<GuestConnection>,
    pub(super) finished: bool,
    setup: Setup,
}

/// The setup batch of a transaction: held until the first statement, then its answer.
#[derive(Debug)]
pub(super) enum Setup {
    Held(GuestBegin),
    // The owner of the connection has taken the held batch to send it.
    Sending,
    Answered(BeginAnswer),
}

pub(super) type SharedTxnState = Arc<Mutex<TxnState>>;

pub(crate) struct Transaction {
    pub(super) state: SharedTxnState,
    pub(super) finish: Mutex<Option<[String; 3]>>,
    statement_timeout_ms: u32,
    read: bool,
}

impl fmt::Debug for Transaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transaction").finish_non_exhaustive()
    }
}

impl Transaction {
    pub(super) fn new(
        connection: GuestConnection,
        setup: Setup,
        statement_timeout_ms: u32,
        read: bool,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(TxnState {
                conn: Some(connection),
                finished: false,
                setup,
            })),
            finish: Mutex::new(None),
            statement_timeout_ms,
            read,
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        let mut state = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.finished = true;
        let connection = state.conn.take();
        drop(state);
        if let Some(connection) = connection {
            tracing::warn!(
                "wamn:postgres transaction dropped without commit/rollback; destroying connection"
            );
            drop(connection);
        }
    }
}

impl Transaction {
    pub(crate) async fn query(
        &self,
        execution: InvocationExecution,
        sql: String,
        params: Vec<SqlValue>,
        statement_span: tracing::Span,
    ) -> Result<SqlRows, SqlError> {
        let (connection, held) = take_session(&self.state)?;
        open_stream(
            connection,
            held,
            Arc::clone(&self.state),
            execution,
            sql,
            params,
            statement_span,
        )
        .await
    }

    /// Send a held setup batch alone and wait for its answer.
    pub(crate) async fn send_setup(&self) -> Result<(), SqlError> {
        let connection = take_begun(&self.state).await?;
        restore_connection(connection, &self.state);
        Ok(())
    }

    pub(crate) fn stage_finish(&self, operation: &CanonicalName, key: &str, result: String) {
        self.stage_result(operation, key, result);
    }

    pub(crate) async fn wal_position(&self) -> Result<String, SqlError> {
        if self.read {
            // A read takes its position in the setup batch, before its snapshot.
            let connection = take_begun(&self.state).await?;
            let position = match &self
                .state
                .lock()
                .map_err(|_| SqlError::closed_transaction())?
                .setup
            {
                Setup::Answered(answer) => answer.wal_position.clone(),
                Setup::Held(_) | Setup::Sending => None,
            };
            restore_connection(connection, &self.state);
            return position.ok_or_else(SqlError::closed_transaction);
        }
        with_txn_conn(&self.state, |mut connection| async move {
            let result = async {
                let session = connection.connection();
                let statement = session
                    .prepare("SELECT pg_current_wal_lsn()::text", &[])
                    .await?;
                session
                    .client()
                    .query_one(&statement, &[])
                    .await?
                    .try_get(0)
            }
            .instrument(tracing::info_span!("wamn.postgres.wal_position"))
            .await;
            (connection, result)
        })
        .await
    }

    pub(crate) async fn counter_sequence(
        &self,
        app: &AppName,
        sequence: &str,
    ) -> Result<Option<(String, String)>, SqlError> {
        with_txn_conn(&self.state, |mut connection| async move {
            let result = async {
                let raw = connection.connection();
                let statement = raw.prepare(
                    "SELECT id::text, pattern FROM platform.number_sequence WHERE app = $1 AND name = $2",
                    &[],
                )
                .instrument(tracing::info_span!("wamn.postgres.prepare_number_sequence"))
                .await?;
                raw.client().query_opt(&statement, &[&app.as_str(), &sequence])
                    .instrument(tracing::info_span!("wamn.postgres.read_number_sequence"))
                    .await?
                    .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
                    .transpose()
            }.await;
            (connection, result)
        })
        .await
    }

    pub(crate) async fn lock_number_sequence(
        &self,
        app: &AppName,
        sequence: &str,
        mode: NumberSequenceLock,
    ) -> Result<(), SqlError> {
        let statement = match mode {
            NumberSequenceLock::Shared => {
                "SELECT pg_advisory_xact_lock_shared(hashtext('number_sequence ' || $1), hashtext($2))"
            }
            NumberSequenceLock::Exclusive => {
                "SELECT pg_advisory_xact_lock(hashtext('number_sequence ' || $1), hashtext($2))"
            }
        };
        with_txn_conn(&self.state, |mut connection| async move {
            let result = async {
                let session = connection.connection();
                let prepared = session
                    .prepare(statement, &[Type::TEXT, Type::TEXT])
                    .await?;
                session
                    .client()
                    .execute(&prepared, &[&app.as_str(), &sequence])
                    .await
                    .map(drop)
            }
            .instrument(tracing::info_span!("wamn.postgres.lock_number_sequence"))
            .await;
            (connection, result)
        })
        .await
    }

    pub(crate) async fn previous_counter_patterns(
        &self,
        sequence: &str,
    ) -> Result<Vec<String>, SqlError> {
        with_txn_conn(&self.state, |mut connection| async move {
            let result = async {
                let raw = connection.connection();
                let statement = raw
                    .prepare(
                        "SELECT pattern FROM platform.number_counter_patterns($1::text::uuid)
                     ORDER BY history_position DESC",
                        &[],
                    )
                    .instrument(tracing::info_span!("wamn.postgres.prepare_number_patterns"))
                    .await?;
                raw.client()
                    .query(&statement, &[&sequence])
                    .instrument(tracing::info_span!("wamn.postgres.read_number_patterns"))
                    .await?
                    .into_iter()
                    .map(|row| row.try_get(0))
                    .collect()
            }
            .await;
            (connection, result)
        })
        .await
    }

    pub(crate) async fn set_pattern(
        &self,
        sequence: &str,
        pattern: &str,
        parts: serde_json::Value,
        sequence_counters: &[&str],
        row_counters: &[&str],
    ) -> Result<bool, SqlError> {
        with_txn_conn(&self.state, |mut connection| async move {
            let result = async {
                let raw = connection.connection();
                let statement = raw
                    .prepare(
                        "SELECT platform.set_pattern($1::text::uuid, $2, $3, $4, $5)",
                        &[],
                    )
                    .instrument(tracing::info_span!(
                        "wamn.postgres.prepare_set_number_pattern"
                    ))
                    .await?;
                raw.client()
                    .query_one(
                        &statement,
                        &[
                            &sequence,
                            &pattern,
                            &parts,
                            &sequence_counters,
                            &row_counters,
                        ],
                    )
                    .instrument(tracing::info_span!("wamn.postgres.set_number_pattern"))
                    .await?
                    .try_get(0)
            }
            .await;
            (connection, result)
        })
        .await
    }

    pub(crate) async fn set_counter(
        &self,
        sequence: &str,
        counter: &str,
        key: &str,
        value: i64,
    ) -> Result<(), SqlError> {
        with_txn_conn(&self.state, |mut connection| async move {
            let result = async {
                let raw = connection.connection();
                let statement = raw
                    .prepare(
                        "SELECT platform.set_counter($1::text::uuid, $2, $3, $4)",
                        &[],
                    )
                    .instrument(tracing::info_span!("wamn.postgres.prepare_set_counter"))
                    .await?;
                raw.client()
                    .execute(&statement, &[&sequence, &counter, &key, &value])
                    .instrument(tracing::info_span!("wamn.postgres.set_counter"))
                    .await
                    .map(drop)
            }
            .await;
            (connection, result)
        })
        .await
    }

    /// Commit the transaction.
    ///
    /// # Errors
    ///
    /// Returns [`CommitFailure::Uncertain`] if the host cannot confirm the
    /// transaction identity or the outcome of `COMMIT`.
    pub(crate) async fn commit(
        &self,
        execution: Option<InvocationExecution>,
    ) -> Result<(), CommitFailure> {
        let state = &self.state;
        let connection = take_conn(state).map_err(CommitFailure::Uncertain)?;
        if let Ok(mut transaction) = state.lock() {
            transaction.finished = true;
        }
        let execution =
            execution.ok_or(CommitFailure::Uncertain(SqlError::ConnectionUnavailable))?;
        let finish = self
            .finish
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        // A claim sends its setup batch at begin, so a held batch has no result to record.
        let Some(xid) = take_xid(state).map_err(CommitFailure::Uncertain)? else {
            connection.repool();
            return Ok(());
        };
        super::write_log::commit_transaction(
            connection,
            &xid,
            finish.as_ref(),
            self.statement_timeout_ms,
            &execution,
        )
        .await
    }

    /// Finish a read. A read-only transaction sends its commit and reset and
    /// returns before their answer. Any other transaction commits as
    /// [`Self::commit`] does.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::commit`]. A read-only transaction returns
    /// an error only if it cannot send the batch.
    pub(crate) async fn finish_read(
        &self,
        execution: Option<InvocationExecution>,
    ) -> Result<(), CommitFailure> {
        if !self.read {
            return self.commit(execution).await;
        }
        let state = &self.state;
        let connection = take_conn(state).map_err(CommitFailure::Uncertain)?;
        if let Ok(mut transaction) = state.lock() {
            transaction.finished = true;
        }
        let execution =
            execution.ok_or(CommitFailure::Uncertain(SqlError::ConnectionUnavailable))?;
        // A read with no statement sent nothing and opened no transaction.
        let Some(xid) = take_xid(state).map_err(CommitFailure::Uncertain)? else {
            connection.repool();
            return Ok(());
        };
        super::write_log::send_read_commit(
            connection,
            &xid,
            self.statement_timeout_ms,
            execution.deadline(),
        )
        .await
    }

    /// Roll the transaction back.
    ///
    /// # Errors
    ///
    /// Returns an error and destroys the connection if the identity differs
    /// or the host cannot roll back the transaction.
    /// Returns `Ok` if the connection was lost.
    pub(crate) async fn rollback(&self) -> Result<(), SqlError> {
        struct FinishRollback<'a>(&'a Mutex<TxnState>);

        impl Drop for FinishRollback<'_> {
            fn drop(&mut self) {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .finished = true;
            }
        }

        let connection = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| SqlError::closed_transaction())?;
            match state.conn.take() {
                Some(connection) => {
                    // Use the same busy state as a query that owns the connection.
                    state.finished = false;
                    connection
                }
                None if state.finished => return Ok(()),
                None => return Err(SqlError::closed_transaction()),
            }
        };
        let _finish = FinishRollback(&self.state);
        let Some(xid) = take_xid(&self.state)? else {
            connection.repool();
            return Ok(());
        };
        let result = super::identity::rollback_guest_transaction(
            connection,
            &xid,
            self.statement_timeout_ms,
        )
        .await;
        match result {
            Err(SqlError::ConnectionUnavailable) => Ok(()),
            finished => finished,
        }
    }
}

pub(super) fn close_statement_access(state: &SharedTxnState, rollback: Option<GuestConnection>) {
    if let Ok(mut transaction) = state.lock()
        && !transaction.finished
    {
        transaction.finished = true;
        transaction.conn = rollback;
    }
}

pub(super) fn restore_connection(connection: GuestConnection, state: &SharedTxnState) {
    let Ok(mut transaction) = state.lock() else {
        return;
    };
    if !transaction.finished {
        transaction.conn = Some(connection);
    }
}

pub(super) fn take_conn(state: &SharedTxnState) -> Result<GuestConnection, SqlError> {
    let mut st = state.lock().map_err(|_| SqlError::closed_transaction())?;
    if st.finished {
        return Err(SqlError::closed_transaction());
    }
    st.conn.take().ok_or_else(SqlError::closed_transaction)
}

/// Take the connection and the setup batch that no statement has sent yet.
pub(super) fn take_session(
    state: &SharedTxnState,
) -> Result<(GuestConnection, Option<GuestBegin>), SqlError> {
    let connection = take_conn(state)?;
    let mut st = state.lock().map_err(|_| SqlError::closed_transaction())?;
    let held = match std::mem::replace(&mut st.setup, Setup::Sending) {
        Setup::Held(begin) => Some(begin),
        sent => {
            st.setup = sent;
            None
        }
    };
    Ok((connection, held))
}

/// Keep the answer of the setup batch.
pub(super) fn record_setup(state: &SharedTxnState, answer: BeginAnswer) {
    if let Ok(mut transaction) = state.lock() {
        transaction.setup = Setup::Answered(answer);
    }
}

/// Take the transaction ID. `None` means that the setup batch is still held,
/// so the connection sent nothing and has no transaction.
fn take_xid(state: &SharedTxnState) -> Result<Option<String>, SqlError> {
    let mut st = state.lock().map_err(|_| SqlError::closed_transaction())?;
    match std::mem::replace(&mut st.setup, Setup::Sending) {
        Setup::Held(_) => Ok(None),
        Setup::Answered(answer) => Ok(Some(answer.xid)),
        Setup::Sending => Err(SqlError::closed_transaction()),
    }
}

/// Take the connection after its setup batch has run. A held batch goes alone,
/// and the host waits for its answer.
pub(super) async fn take_begun(state: &SharedTxnState) -> Result<GuestConnection, SqlError> {
    let (mut connection, held) = take_session(state)?;
    if let Some(mut begin) = held {
        match begin.bind(connection.connection(), None).await {
            Ok(answer) => record_setup(state, answer),
            Err(error) => {
                // A failed setup batch leaves no transaction to roll back.
                close_statement_access(state, None);
                return Err(error);
            }
        }
    }
    Ok(connection)
}

/// Run `op` with the transaction's connection. Destroy a lost connection or one
/// with a stale prepared statement. Other errors leave it for guest rollback.
async fn with_txn_conn<T, F, Fut>(state: &SharedTxnState, op: F) -> Result<T, SqlError>
where
    F: FnOnce(GuestConnection) -> Fut,
    Fut: std::future::Future<Output = (GuestConnection, Result<T, tokio_postgres::Error>)>,
{
    let connection = take_begun(state).await?;
    let (connection, result) = op(connection).await;
    match result {
        Ok(v) => {
            restore_connection(connection, state);
            Ok(v)
        }
        Err(e) => {
            let mapped = map_guest_error(&e);
            if stale_statement(&e) || guest_connection_lost(&e) {
                close_statement_access(state, None);
                drop(connection);
            } else {
                restore_connection(connection, state);
            }
            Err(mapped)
        }
    }
}
