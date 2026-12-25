//! Connection ownership and completion for an operation transaction.

use std::sync::{Arc, Mutex};

use sqlx::Statement as _;
use tracing::Instrument as _;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_package::canonical_name::CanonicalName;
use wamn_postgres::{
    ConnectionGuard, DatabaseFault, Object, SqlError, connection_lost, destroy_connection,
    map_pg_error,
};
use wamn_registry::AppName;

use super::query::{open_stream, stale_statement};
use super::{CommitFailure, SqlRows, SqlValue};
use crate::topic_sender::TopicQueue;

#[derive(Debug, Clone, Copy)]
pub(crate) enum NumberSequenceLock {
    Shared,
    Exclusive,
}

#[derive(Debug)]
pub(super) struct TxnState {
    // A finished handle can keep its connection for host rollback.
    conn: Option<Object>,
    pub(super) finished: bool,
    /// The cause of the first guest statement that failed.
    statement_fault: Option<DatabaseFault>,
}

pub(super) type SharedTxnState = Arc<Mutex<TxnState>>;

#[derive(Debug)]
pub(crate) struct Transaction {
    pub(super) state: SharedTxnState,
    pub(super) finish: Mutex<Option<[String; 3]>>,
    pub(crate) topics: TopicQueue,
    statement_timeout_ms: u32,
    wal_position: Option<String>,
    read: bool,
}

impl Transaction {
    pub(super) fn new(
        connection: ConnectionGuard,
        statement_timeout_ms: u32,
        wal_position: Option<String>,
        read: bool,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(TxnState {
                conn: Some(connection.into_connection()),
                finished: false,
                statement_fault: None,
            })),
            finish: Mutex::new(None),
            topics: TopicQueue::default(),
            statement_timeout_ms,
            wal_position,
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
            destroy_connection(connection);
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
        let connection =
            take_conn(&self.state).inspect_err(|error| keep_statement_fault(&self.state, error))?;
        let connection = ConnectionGuard::new(connection);
        open_stream(
            connection,
            Arc::clone(&self.state),
            execution,
            sql,
            params,
            statement_span,
        )
        .await
    }

    /// The cause of the first guest statement that failed.
    pub(crate) fn statement_fault(&self) -> Option<DatabaseFault> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .statement_fault
            .clone()
    }

    pub(crate) fn stage_finish(&self, operation: &CanonicalName, key: &str, result: String) {
        self.stage_result(operation, key, result);
    }

    pub(crate) async fn wal_position(&self) -> Result<String, SqlError> {
        if let Some(position) = &self.wal_position {
            let state = self
                .state
                .lock()
                .map_err(|_| SqlError::closed_transaction())?;
            if state.finished || state.conn.is_none() {
                return Err(SqlError::closed_transaction());
            }
            return Ok(position.to_owned());
        }
        with_txn_conn(&self.state, |mut connection| async move {
            let result = sqlx::query_scalar("SELECT pg_current_wal_lsn()::text")
                .fetch_one(connection.connection())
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
                let statement = sqlx::Executor::prepare(
                    &mut *raw,
                    sqlx::SqlSafeStr::into_sql_str("SELECT id::text, pattern FROM platform.number_sequence WHERE app = $1 AND name = $2"),
                )
                .instrument(tracing::info_span!("wamn.postgres.prepare_number_sequence"))
                .await?;
                sqlx::query_as(statement.sql().clone())
                    .bind(app.as_str())
                    .bind(sequence)
                    .fetch_optional(raw)
                    .instrument(tracing::info_span!("wamn.postgres.read_number_sequence"))
                    .await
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
            let result = sqlx::query(statement)
                .bind(app.as_str())
                .bind(sequence)
                .execute(connection.connection())
                .instrument(tracing::info_span!("wamn.postgres.lock_number_sequence"))
                .await
                .map(drop);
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
                let statement = sqlx::Executor::prepare(
                    &mut *raw,
                    sqlx::SqlSafeStr::into_sql_str(
                        "SELECT pattern FROM platform.number_counter_patterns($1::text::uuid)
                         ORDER BY history_position DESC",
                    ),
                )
                .instrument(tracing::info_span!("wamn.postgres.prepare_number_patterns"))
                .await?;
                statement
                    .query_scalar()
                    .bind(sequence)
                    .fetch_all(raw)
                    .instrument(tracing::info_span!("wamn.postgres.read_number_patterns"))
                    .await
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
                let statement = sqlx::Executor::prepare(
                    &mut *raw,
                    sqlx::SqlSafeStr::into_sql_str(
                        "SELECT platform.set_pattern($1::text::uuid, $2, $3, $4, $5)",
                    ),
                )
                .instrument(tracing::info_span!(
                    "wamn.postgres.prepare_set_number_pattern"
                ))
                .await?;
                statement
                    .query_scalar()
                    .bind(sequence)
                    .bind(pattern)
                    .bind(parts)
                    .bind(sequence_counters)
                    .bind(row_counters)
                    .fetch_one(raw)
                    .instrument(tracing::info_span!("wamn.postgres.set_number_pattern"))
                    .await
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
                let statement = sqlx::Executor::prepare(
                    &mut *raw,
                    sqlx::SqlSafeStr::into_sql_str(
                        "SELECT platform.set_counter($1::text::uuid, $2, $3, $4)",
                    ),
                )
                .instrument(tracing::info_span!("wamn.postgres.prepare_set_counter"))
                .await?;
                sqlx::query(statement.sql().clone())
                    .bind(sequence)
                    .bind(counter)
                    .bind(key)
                    .bind(value)
                    .execute(raw)
                    .instrument(tracing::info_span!("wamn.postgres.set_counter"))
                    .await
                    .map(drop)
            }
            .await;
            (connection, result)
        })
        .await
    }

    /// Commit the transaction and send its topic messages.
    ///
    /// # Errors
    ///
    /// Returns [`CommitFailure::Uncertain`] if the host cannot confirm the
    /// outcome of `COMMIT`.
    pub(crate) async fn commit(
        &self,
        execution: Option<InvocationExecution>,
    ) -> Result<(), CommitFailure> {
        let messages = self.topics.close();
        let result = self.commit_sql(execution).await;
        // No await after the commit result, so that a cancelled request cannot stop the send.
        messages.settle(&result);
        result
    }

    async fn commit_sql(
        &self,
        execution: Option<InvocationExecution>,
    ) -> Result<(), CommitFailure> {
        let state = &self.state;
        let connection = take_conn(state).map_err(CommitFailure::Uncertain)?;
        let connection = ConnectionGuard::new(connection);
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
        super::write_log::commit_transaction(
            connection,
            finish.as_ref(),
            self.read,
            self.statement_timeout_ms,
            &execution,
        )
        .await
    }

    /// Roll the transaction back.
    ///
    /// # Errors
    ///
    /// Returns an error and destroys the connection if the host cannot roll
    /// back the transaction.
    /// Returns `Ok` if the connection was lost.
    pub(crate) async fn rollback(&self) -> Result<(), SqlError> {
        match self.try_rollback().await {
            Err(SqlError::ConnectionUnavailable) => Ok(()),
            finished => finished,
        }
    }

    /// Roll the transaction back before `deadline` and report a lost connection.
    ///
    /// # Errors
    ///
    /// Returns an error and destroys the connection if the host cannot roll
    /// back the transaction before the deadline.
    /// Returns [`SqlError::ConnectionUnavailable`] if the connection was lost.
    pub(crate) async fn rollback_before(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<(), SqlError> {
        // On a timeout, the dropped guard destroys the connection.
        tokio::time::timeout_at(deadline, self.try_rollback())
            .await
            .unwrap_or(Err(SqlError::DeadlineElapsed))
    }

    async fn try_rollback(&self) -> Result<(), SqlError> {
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
                    ConnectionGuard::new(connection)
                }
                None if state.finished => return Err(SqlError::ConnectionUnavailable),
                None => return Err(SqlError::closed_transaction()),
            }
        };
        let _finish = FinishRollback(&self.state);
        super::identity::rollback_guest_transaction(connection, self.statement_timeout_ms)
            .await
            .map_err(|error| map_pg_error(&error))
    }
}

/// Keep the cause of a failed guest statement, unless an earlier one failed.
pub(super) fn keep_statement_fault(state: &SharedTxnState, error: &SqlError) {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .statement_fault
        .get_or_insert_with(|| error.into());
}

pub(super) fn close_statement_access(state: &SharedTxnState, rollback: Option<ConnectionGuard>) {
    if let Ok(mut transaction) = state.lock()
        && !transaction.finished
    {
        transaction.finished = true;
        transaction.conn = rollback.map(ConnectionGuard::into_connection);
    }
}

pub(super) fn restore_connection(connection: ConnectionGuard, state: &SharedTxnState) {
    let Ok(mut transaction) = state.lock() else {
        return;
    };
    if !transaction.finished {
        transaction.conn = Some(connection.into_connection());
    }
}

pub(super) fn take_conn(state: &SharedTxnState) -> Result<Object, SqlError> {
    let mut st = state.lock().map_err(|_| SqlError::closed_transaction())?;
    if st.finished {
        return Err(SqlError::closed_transaction());
    }
    st.conn.take().ok_or_else(SqlError::closed_transaction)
}

/// Run `op` with the transaction's connection. Destroy a lost connection or one
/// with a stale prepared statement. Other errors leave it for guest rollback.
async fn with_txn_conn<T, F, Fut>(state: &SharedTxnState, op: F) -> Result<T, SqlError>
where
    F: FnOnce(ConnectionGuard) -> Fut,
    Fut: std::future::Future<Output = (ConnectionGuard, Result<T, sqlx::Error>)>,
{
    let connection = ConnectionGuard::new(take_conn(state)?);
    let (connection, result) = op(connection).await;
    match result {
        Ok(v) => {
            restore_connection(connection, state);
            Ok(v)
        }
        Err(e) => {
            let mapped = map_pg_error(&e);
            if stale_statement(&e) || connection_lost(&e) {
                close_statement_access(state, None);
                drop(connection);
            } else {
                restore_connection(connection, state);
            }
            Err(mapped)
        }
    }
}
