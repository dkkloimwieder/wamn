//! Host ownership of an operation transaction and its known result.

use std::sync::Arc;

use wamn_engine::invocation_scope::InvocationExecution;
use wamn_package::canonical_name::CanonicalName;

use super::operation_sql::{Claim, ClaimRequest, CommitFailure, DatabaseTarget, Transaction};
use super::types::into_guest_error;
use super::{OperationHost, PgError};
use super::{operation_sql, scope_registry};

/// The host transaction of one request. The guest borrows its query handle.
#[derive(Debug, Clone)]
pub struct OperationTransaction {
    pub(super) session: Arc<Transaction>,
    known_result: bool,
}

/// Whether the Postgres commit could have changed durable data.
#[derive(Debug)]
pub enum PgCommitFailure {
    RolledBack(PgError),
    Uncertain(PgError),
}

impl std::fmt::Display for PgCommitFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RolledBack(error) => write!(formatter, "the commit rolled back: {error:?}"),
            Self::Uncertain(error) => {
                write!(formatter, "the commit outcome is unknown: {error:?}")
            }
        }
    }
}

impl std::error::Error for PgCommitFailure {}

fn commit_failure(failure: CommitFailure) -> PgCommitFailure {
    match failure {
        CommitFailure::RolledBack(error) => PgCommitFailure::RolledBack(into_guest_error(error)),
        CommitFailure::Uncertain(error) => PgCommitFailure::Uncertain(into_guest_error(error)),
    }
}

impl OperationTransaction {
    pub(super) fn finish_opaque(&self, operation: &CanonicalName, key: &str, result: String) {
        if !self.known_result {
            self.session.stage_finish(operation, key, result);
        }
    }

    pub(super) async fn wal_position(&self) -> Result<String, PgError> {
        self.session.wal_position().await.map_err(into_guest_error)
    }

    pub async fn commit(
        &self,
        execution: Option<InvocationExecution>,
    ) -> Result<(), PgCommitFailure> {
        self.session.commit(execution).await.map_err(commit_failure)
    }

    /// Finish a read. A read-only transaction returns before the commit answer.
    pub(super) async fn finish_read(
        &self,
        execution: Option<InvocationExecution>,
    ) -> Result<(), PgCommitFailure> {
        self.session
            .finish_read(execution)
            .await
            .map_err(commit_failure)
    }

    pub async fn rollback(&self) -> Result<(), PgError> {
        self.session.rollback().await.map_err(into_guest_error)
    }
}

impl OperationHost {
    /// Begin a transaction and wait for its setup batch.
    pub async fn begin_operation_transaction(
        &self,
        scope: &str,
    ) -> Result<OperationTransaction, PgError> {
        let transaction = self.hold_operation_transaction(scope).await?;
        transaction
            .session
            .send_setup()
            .await
            .map_err(into_guest_error)?;
        Ok(transaction)
    }

    /// Check out a connection and hold the setup batch for the first guest
    /// statement. Sends nothing.
    pub(super) async fn hold_operation_transaction(
        &self,
        scope: &str,
    ) -> Result<OperationTransaction, PgError> {
        let (transaction, _) = self.begin_transaction(scope, None).await?;
        Ok(transaction)
    }

    pub(super) async fn begin_claimed_transaction(
        &self,
        scope: &str,
        request: ClaimRequest<'_>,
        known_result: Option<String>,
        claim_started: &mut bool,
    ) -> Result<(OperationTransaction, Claim), PgError> {
        let (mut transaction, claimed) = self
            .begin_transaction(scope, Some((&request, claim_started)))
            .await?;
        let claim = if claimed {
            Claim::New
        } else {
            transaction
                .session
                .read_claim(&request)
                .await
                .map_err(into_guest_error)?
        };
        if matches!(claim, Claim::New)
            && let Some(result) = known_result
        {
            transaction
                .session
                .stage_finish(request.operation, request.key, result);
            transaction.known_result = true;
        }
        Ok((transaction, claim))
    }

    async fn begin_transaction(
        &self,
        scope: &str,
        claim: Option<(&ClaimRequest<'_>, &mut bool)>,
    ) -> Result<(OperationTransaction, bool), PgError> {
        let identity = scope_registry::require_sql_identity(&self.scopes, scope)?;
        let project = scope_registry::project_for(&self.scopes, scope);
        let target = DatabaseTarget {
            project: &project,
            env: identity
                .project_env_key
                .as_ref()
                .expect("required SQL identity"),
        };
        let read = scope_registry::active_read(&self.scopes, scope);
        let causation = if read {
            None
        } else {
            scope_registry::current_run_for(&self.scopes, scope)
        };
        let (session, claimed) =
            operation_sql::begin(&self.store, target, &identity, read, causation, claim)
                .await
                .map_err(into_guest_error)?;
        Ok((
            OperationTransaction {
                session,
                known_result: false,
            },
            claimed,
        ))
    }
}
