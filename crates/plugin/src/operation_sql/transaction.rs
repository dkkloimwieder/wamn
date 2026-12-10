//! Connection ownership and completion for an operation transaction.

use std::fmt;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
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
    /// The held setup batch carries the write-log claim.
    pub(super) claim: bool,
    /// Wakes a claim confirmation that waits for the answer of a sent batch.
    settled: Arc<Notify>,
}

/// The setup batch of a transaction: held until the first statement, then its answer.
#[derive(Debug)]
pub(super) enum Setup {
    Held(GuestBegin),
    // The owner of the connection has taken the held batch to send it.
    Sending,
    Answered(BeginAnswer),
    /// The run of the operation does not count. The write-log claim found its
    /// key taken, or the run ended at its deadline before the claim answered.
    /// The host rolls back and claims the key again. The transaction with this
    /// ID is open, and without an ID the claim aborted it. A kept connection
    /// is for the rollback.
    Discarded(Option<String>),
    /// The batch failed with this error.
    Failed(SqlError),
}

/// The error of a setup batch for the statement or host step that sent it.
pub(super) struct SetupFailure {
    pub(super) error: SqlError,
    /// The transaction is open, and the host rolls it back on the connection.
    pub(super) rollback: bool,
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
        claim: bool,
        statement_timeout_ms: u32,
        read: bool,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(TxnState {
                conn: Some(connection),
                finished: false,
                setup,
                claim,
                settled: Arc::default(),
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

    /// Confirm the write-log claim of the setup batch after the operation ran.
    /// A claim that no statement sent goes alone now. A sent claim waits for
    /// the statement that sent it to keep its answer. `false` means that the
    /// run does not count: the transaction only rolls back.
    ///
    /// # Errors
    ///
    /// Returns the error of the setup batch.
    pub(crate) async fn claim_held(&self) -> Result<bool, SqlError> {
        loop {
            let settled = {
                let state = self
                    .state
                    .lock()
                    .map_err(|_| SqlError::closed_transaction())?;
                let waits = match &state.setup {
                    Setup::Held(_) | Setup::Answered(_) => false,
                    Setup::Sending => true,
                    // The statement that sent the batch still places its connection.
                    Setup::Discarded(_) | Setup::Failed(_) => {
                        state.conn.is_none() && !state.finished
                    }
                };
                if !waits {
                    break;
                }
                // A future made before the wake-up receives it.
                Arc::clone(&state.settled).notified_owned()
            };
            settled.await;
        }
        let held = matches!(
            self.state
                .lock()
                .map_err(|_| SqlError::closed_transaction())?
                .setup,
            Setup::Held(_)
        );
        if held && let Ok(connection) = take_begun(&self.state).await {
            restore_connection(connection, &self.state);
        }
        match &mut self
            .state
            .lock()
            .map_err(|_| SqlError::closed_transaction())?
            .setup
        {
            Setup::Answered(_) => Ok(true),
            Setup::Discarded(_) => Ok(false),
            Setup::Failed(error) => Err(std::mem::replace(error, SqlError::closed_transaction())),
            Setup::Held(_) | Setup::Sending => Err(SqlError::closed_transaction()),
        }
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
                Setup::Held(_) | Setup::Sending | Setup::Discarded(_) | Setup::Failed(_) => None,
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
        // The host confirms a claim before it commits, so a held batch has no result to record.
        let xid = match take_opened(state).map_err(CommitFailure::Uncertain)? {
            Opened::Nothing => {
                connection.repool();
                return Ok(());
            }
            Opened::Transaction(xid) => xid,
            Opened::Aborted => {
                return Err(CommitFailure::RolledBack(SqlError::closed_transaction()));
            }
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
        let xid = match take_opened(state).map_err(CommitFailure::Uncertain)? {
            Opened::Nothing => {
                connection.repool();
                return Ok(());
            }
            Opened::Transaction(xid) => xid,
            Opened::Aborted => {
                return Err(CommitFailure::RolledBack(SqlError::closed_transaction()));
            }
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
        let xid = match take_opened(&self.state)? {
            Opened::Nothing => {
                connection.repool();
                return Ok(());
            }
            Opened::Transaction(xid) => Some(xid),
            Opened::Aborted => None,
        };
        let result = super::identity::rollback_guest_transaction(
            connection,
            xid.as_deref(),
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
        transaction.settled.notify_waiters();
    }
}

pub(super) fn restore_connection(connection: GuestConnection, state: &SharedTxnState) {
    let Ok(mut transaction) = state.lock() else {
        return;
    };
    if !transaction.finished {
        transaction.conn = Some(connection);
        transaction.settled.notify_waiters();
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

/// Keep the outcome of a sent setup batch. `last_started` says whether its
/// setup statements ran and only its last statement, a held claim, was left.
///
/// # Errors
///
/// Returns the batch error for the statement or host step that sent it.
pub(super) fn record_setup(
    state: &SharedTxnState,
    answer: Result<BeginAnswer, SqlError>,
    last_started: bool,
) -> Result<(), SetupFailure> {
    let (setup, outcome) = match answer {
        Ok(answer) => (Setup::Answered(answer), Ok(())),
        Err(error) if last_started && super::write_log::claim_taken(&error) => (
            Setup::Discarded(None),
            Err(SetupFailure {
                error,
                rollback: true,
            }),
        ),
        // A failed setup batch leaves no transaction to roll back.
        Err(error) => (
            Setup::Failed(error.clone()),
            Err(SetupFailure {
                error,
                rollback: false,
            }),
        ),
    };
    if let Ok(mut transaction) = state.lock() {
        transaction.setup = setup;
        transaction.settled.notify_waiters();
    }
    outcome
}

/// Keep the answer of a held claim that came after its statement ended, and
/// return whether the host rolls back on the connection. After the invocation
/// deadline the run does not count, so a claim that holds discards the run as
/// a taken key does. Its rollback waits behind the statement on the same
/// connection, so that the claim again at begin finds no claim of this run.
pub(super) fn record_late_claim(
    state: &SharedTxnState,
    answer: Result<BeginAnswer, SqlError>,
    last_started: bool,
    deadline_passed: bool,
) -> bool {
    let answer = match answer {
        Ok(answer) if deadline_passed => {
            if let Ok(mut transaction) = state.lock() {
                transaction.setup = Setup::Discarded(Some(answer.xid));
                transaction.settled.notify_waiters();
            }
            return true;
        }
        answer => answer,
    };
    record_setup(state, answer, last_started).map_or_else(|failure| failure.rollback, |()| false)
}

/// Keep the error of a setup batch that a statement sent but whose answer it did not read.
pub(super) fn record_unanswered_setup(state: &SharedTxnState, error: &SqlError) {
    if let Ok(mut transaction) = state.lock()
        && matches!(transaction.setup, Setup::Sending)
    {
        transaction.setup = Setup::Failed(error.clone());
        transaction.settled.notify_waiters();
    }
}

/// Fails a held claim whose answer is lost with its connection, so that a
/// claim confirmation does not wait for it.
struct UnansweredClaim<'a>(Option<&'a SharedTxnState>);

impl Drop for UnansweredClaim<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.0
            && let Ok(mut transaction) = state.lock()
            && transaction.claim
            && matches!(transaction.setup, Setup::Sending)
        {
            transaction.setup = Setup::Failed(SqlError::ConnectionUnavailable);
            transaction.finished = true;
            transaction.settled.notify_waiters();
        }
    }
}

/// What the connection holds after its setup batch.
enum Opened {
    /// The setup batch is still held, so the connection opened no transaction.
    Nothing,
    /// The open transaction with this ID.
    Transaction(String),
    /// A transaction that the write-log claim aborted.
    Aborted,
}

fn take_opened(state: &SharedTxnState) -> Result<Opened, SqlError> {
    let mut st = state.lock().map_err(|_| SqlError::closed_transaction())?;
    match std::mem::replace(&mut st.setup, Setup::Sending) {
        Setup::Held(_) => Ok(Opened::Nothing),
        Setup::Answered(answer) => Ok(Opened::Transaction(answer.xid)),
        Setup::Discarded(Some(xid)) => Ok(Opened::Transaction(xid)),
        Setup::Discarded(None) => Ok(Opened::Aborted),
        Setup::Sending | Setup::Failed(_) => Err(SqlError::closed_transaction()),
    }
}

/// Take the connection after its setup batch has run. A held batch goes alone,
/// and the host waits for its answer.
pub(super) async fn take_begun(state: &SharedTxnState) -> Result<GuestConnection, SqlError> {
    let (mut connection, held) = take_session(state)?;
    if let Some(mut begin) = held {
        // A caller that drops this future drops the connection with it.
        let mut unanswered = UnansweredClaim(Some(state));
        let mut last_started = false;
        let answer = begin
            .bind(connection.connection(), Some(&mut last_started))
            .await;
        unanswered.0 = None;
        if let Err(failure) = record_setup(state, answer, last_started) {
            close_statement_access(state, failure.rollback.then_some(connection));
            return Err(failure.error);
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
