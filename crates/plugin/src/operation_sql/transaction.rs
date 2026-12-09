//! Connection ownership and completion for an operation transaction.

use std::sync::{Arc, Mutex};

use sqlx::Statement as _;
use tracing::Instrument as _;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_package::canonical_name::CanonicalName;
use wamn_postgres::{
    ConnectionGuard, Object, SqlError, connection_lost, destroy_connection, map_pg_error,
};
use wamn_registry::AppName;

use super::query::open_stream;
use super::{Claim, CommitFailure, SqlRows, SqlValue};

#[derive(Debug, Clone, Copy)]
pub(crate) enum NumberSequenceLock {
    Shared,
    Exclusive,
}

#[derive(Debug)]
pub(super) struct TxnState {
    conn: Option<Object>,
    pub(super) finished: bool,
    pub(super) outcome_uncertain: bool,
}

pub(super) type SharedTxnState = Arc<Mutex<TxnState>>;

#[derive(Debug)]
pub(crate) struct Transaction {
    pub(super) state: SharedTxnState,
    pub(super) finish: Mutex<Option<[String; 3]>>,
    xid: Arc<str>,
    statement_timeout_ms: u32,
    wal_position: Option<String>,
}

impl Transaction {
    pub(super) fn new(
        connection: ConnectionGuard,
        xid: String,
        statement_timeout_ms: u32,
        wal_position: Option<String>,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(TxnState {
                conn: Some(connection.into_connection()),
                finished: false,
                outcome_uncertain: false,
            })),
            finish: Mutex::new(None),
            xid: xid.into(),
            statement_timeout_ms,
            wal_position,
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        let mut state = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let finished = state.finished;
        state.finished = true;
        let connection = state.conn.take();
        drop(state);
        if let Some(connection) = connection {
            if finished {
                drop(connection);
            } else {
                tracing::warn!(
                    "wamn:postgres transaction dropped without commit/rollback; destroying connection"
                );
                destroy_connection(connection);
            }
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
        let connection = ConnectionGuard::new(take_conn(&self.state)?);
        open_stream(
            connection,
            Arc::clone(&self.state),
            Arc::clone(&self.xid),
            execution,
            sql,
            params,
            statement_span,
        )
        .await
    }

    pub(crate) async fn claim(
        &self,
        operation: &CanonicalName,
        key: &str,
        request: Vec<u8>,
    ) -> Result<Claim, SqlError> {
        self.claim_request(operation, key, request).await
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
        sequence_counters: &[&str],
        row_counters: &[&str],
    ) -> Result<bool, SqlError> {
        with_txn_conn(&self.state, |mut connection| async move {
            let result = async {
                let raw = connection.connection();
                let statement = sqlx::Executor::prepare(
                    &mut *raw,
                    sqlx::SqlSafeStr::into_sql_str(
                        "SELECT platform.set_pattern($1::text::uuid, $2, $3, $4)",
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
            &self.xid,
            finish.as_ref(),
            self.statement_timeout_ms,
            &execution,
        )
        .await
    }

    /// Roll the transaction back.
    ///
    /// # Errors
    ///
    /// Returns the session error if the host cannot confirm the transaction ID after a guest statement.
    /// Returns other `ROLLBACK` errors after destroying the connection.
    /// Returns `Ok` if the connection was lost in the original transaction.
    pub(crate) async fn rollback(&self) -> Result<(), SqlError> {
        {
            let state = self
                .state
                .lock()
                .map_err(|_| SqlError::closed_transaction())?;
            if state.outcome_uncertain {
                return Err(SqlError::closed_transaction());
            }
            if state.finished && state.conn.is_none() {
                return Ok(());
            }
        }
        let connection = take_conn(&self.state)?;
        let connection = ConnectionGuard::new(connection);
        let result =
            super::identity::rollback_guest_transaction(connection, self.statement_timeout_ms)
                .await
                .map_err(|error| map_pg_error(&error));
        if let Ok(mut transaction) = self.state.lock() {
            transaction.finished = true;
        }
        match result {
            Err(SqlError::ConnectionUnavailable) => Ok(()),
            finished => finished,
        }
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
            // The cache counts can agree after SQLx removes a stale statement.
            let stale_statement = e
                .as_database_error()
                .is_some_and(|error| matches!(error.code().as_deref(), Some("26000" | "0A000")));
            if stale_statement || connection_lost(&e) {
                if let Ok(mut st) = state.lock() {
                    st.finished = true;
                }
                drop(connection);
            } else {
                restore_connection(connection, state);
            }
            Err(mapped)
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt as _;
    use sqlx::types::Uuid;
    use wamn_identity_protocol::{AuthorityClass, workload_role::WorkloadRoleFamily};
    use wamn_postgres::{SessionIdentity, prepare_identity};
    use wamn_routes::{HostOperation, HostRouteSet};
    use wamn_test_infrastructure::{database, identity};

    use super::{ConnectionGuard, InvocationExecution, SqlError, SqlValue, Transaction};

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn guest_commit_closes_the_handle_before_a_pattern_set() -> anyhow::Result<()> {
        let project = database::project().await?;
        let mut admin = project.admin().await?;
        let principal = identity::platform_principal_id(&mut admin, "wamn:provisioning").await?;
        let mut seed =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
        let sequence: Uuid = sqlx::query_scalar(
            "INSERT INTO platform.number_sequence (app, name, pattern)
             VALUES ('receiving', 'orders', 'PO-{seq:n}') RETURNING id",
        )
        .fetch_one(&mut *seed)
        .await?;
        seed.commit().await?;

        let (_, attachment) = HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == HostOperation::NumberSequenceSet)
            .expect("the numbering route is registered");
        let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
        let pool = sqlx::PgPool::connect(login.as_str()).await?;
        let mut connection = ConnectionGuard::new(pool.acquire().await?);
        let identity = SessionIdentity {
            user_id: Some(principal),
            operation: Some(attachment.operation.clone().into()),
            app: Some("receiving".parse()?),
            ..SessionIdentity::default()
        };
        let identity = prepare_identity(AuthorityClass::GuestSql, false, &(&identity).into(), 5000)?;
        let xid = identity.bind(connection.connection()).await?;
        let transaction = Transaction::new(connection, xid, 5000, None);
        let execution = InvocationExecution::default();

        let mut commit = transaction
            .query(
                execution.clone(),
                "COMMIT".into(),
                Vec::new(),
                tracing::Span::none(),
            )
            .await?;
        while commit.batches.next().await.is_some() {}
        assert!(matches!(
            commit.finished.await?,
            Err(SqlError::QueryError((code, _))) if code == "WAMN2"
        ));

        let change = transaction
            .query(
                execution,
                "SELECT platform.set_pattern($1::text::uuid, $2, ARRAY['n'], ARRAY[]::text[])".into(),
                vec![
                    SqlValue::Text(sequence.to_string()),
                    SqlValue::Text("ORDER-{seq:n}".into()),
                ],
                tracing::Span::none(),
            )
            .await;
        assert!(matches!(
            change,
            Err(SqlError::QueryError((code, _))) if code == "WAMN2"
        ));

        let mut observer = database::observer(&project.postgres, &project.database).await?;
        let stored: String = sqlx::query_scalar(
            "SELECT pattern FROM platform.number_sequence WHERE id = $1",
        )
        .bind(sequence)
        .fetch_one(&mut observer)
        .await?;
        assert_eq!(stored, "PO-{seq:n}");
        Ok(())
    }
}
