//! Results and errors from the queued-run lifecycle.

use crate::workflow::WorkflowTrigger;
use crate::{FailType, RunStatus};
use std::fmt::{Debug, Display, Formatter};
use wamn_postgres::{DatabaseCause, DatabaseFault};

/// Stable category for a lease failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseErrorType {
    /// PostgreSQL checkout, transaction, query, or commit failed.
    Storage,
    /// Stored data or a typed database result violated the lease contract.
    Contract,
}

/// A lease failure with its operation and source.
pub struct LeaseError {
    pub type_: LeaseErrorType,
    operation: &'static str,
    pub(super) detail: String,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl LeaseError {
    /// Build a failure of `type` for the named `operation`.
    pub fn new(type_: LeaseErrorType, operation: &'static str, detail: impl Into<String>) -> Self {
        Self {
            type_,
            operation,
            detail: detail.into(),
            source: None,
        }
    }

    /// Retain the underlying failure at a host admission boundary.
    pub fn with_source(
        type_: LeaseErrorType,
        operation: &'static str,
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        let source = source.into();
        Self {
            type_,
            operation,
            detail: source.to_string(),
            source: Some(source),
        }
    }

    /// A storage failure with its native source.
    pub fn storage(
        operation: &'static str,
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self::with_source(LeaseErrorType::Storage, operation, source)
    }

    /// A refusal of the run persistence contract.
    pub fn contract(operation: &'static str, detail: impl Into<String>) -> Self {
        Self::new(LeaseErrorType::Contract, operation, detail)
    }

    /// Invalid stored or supplied data, retaining its parser error.
    pub fn invalid(
        operation: &'static str,
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self::with_source(LeaseErrorType::Contract, operation, source)
    }
}

impl Debug for LeaseError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LeaseError")
            .field("type_", &self.type_)
            .field("operation", &self.operation)
            .field("detail", &self.detail)
            .field("source", &self.source)
            .finish()
    }
}

impl Display for LeaseError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "production lease {} failed: {}",
            self.operation, self.detail
        )
    }
}

impl std::error::Error for LeaseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

impl From<&LeaseError> for DatabaseCause {
    fn from(error: &LeaseError) -> Self {
        let fault = DatabaseFault::find(error).unwrap_or(DatabaseFault::Type(match error.type_ {
            LeaseErrorType::Storage => "unknown",
            LeaseErrorType::Contract => "invalid contract",
        }));
        Self {
            step: error.operation,
            fault,
        }
    }
}

/// Storage-shaped terminal fact derived from one router outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    status: RunStatus,
    terminal_reason: &'static str,
    result: serde_json::Value,
    fail_type: Option<FailType>,
}

impl Completion {
    /// A completed router walk, with its result.
    pub fn completed(result: serde_json::Value) -> Self {
        Self {
            status: RunStatus::Completed,
            terminal_reason: "router-completed",
            result,
            fail_type: None,
        }
    }

    /// A failed router walk and its persisted failure class.
    pub fn failed(result: serde_json::Value, fail_type: FailType) -> Self {
        Self {
            status: RunStatus::Failed,
            terminal_reason: "router-failed",
            result,
            fail_type: Some(fail_type),
        }
    }

    /// The terminal run status.
    pub fn status(&self) -> RunStatus {
        self.status
    }

    /// The persisted terminal reason.
    pub fn terminal_reason(&self) -> &'static str {
        self.terminal_reason
    }

    /// The run result.
    pub fn result(&self) -> &serde_json::Value {
        &self.result
    }

    /// The persisted failure class of a failed walk.
    pub fn fail_type(&self) -> Option<FailType> {
        self.fail_type
    }
}

/// Result of committing a router outcome under the queue lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionResult {
    Terminalized,
    AlreadyTerminal(RunStatus),
    LeaseLost,
    NotFound,
}

/// Result of saving a Response checkpoint under the queue lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointResult {
    Recorded,
    AlreadyTerminal,
    LeaseLost,
    NotFound,
    CheckpointDiffers,
}

/// Result of a lease renewal that checks the lease generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseRenewal {
    Renewed,
    LeaseLost,
}

/// The source of a durable workflow execution.
#[derive(Debug, Clone, Copy)]
pub enum RunTrigger {
    Request,
    Schedule,
    DataChange,
    RunNow,
}

impl RunTrigger {
    /// Persisted trigger vocabulary.
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Request => WorkflowTrigger::Request.as_sql(),
            Self::Schedule => WorkflowTrigger::Schedule.as_sql(),
            Self::DataChange => WorkflowTrigger::DataChange.as_sql(),
            Self::RunNow => "manual",
        }
    }
}

/// Frozen workflow version, input, and execution identity.
#[derive(Debug)]
pub struct RunAdmission<'a> {
    pub app: &'a wamn_registry::AppName,
    pub env: &'a wamn_registry::EnvName,
    pub workflow_id: &'a wamn_package::canonical_name::CanonicalName,
    pub workflow_version: i32,
    pub graph_hash: &'a wamn_digest::Digest,
    pub execution_principal_id: &'a wamn_identity_protocol::PrincipalId,
    pub execution_role: &'a str,
    pub trigger: RunTrigger,
    pub invoked_by: &'a str,
    pub invoked_by_user_id: Option<&'a wamn_identity_protocol::PrincipalId>,
    pub idempotency_key: &'a str,
    pub input: &'a serde_json::Value,
    pub depth: Option<i32>,
}

/// Only the winning insert returns execution authority.
#[derive(Debug, PartialEq, Eq)]
pub enum RunAdmitted {
    Leased { run_id: String, generation: i64 },
    Existing { run_id: String },
    Conflict,
}

/// Result of one lease request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseResult {
    /// No eligible row was visible to this project.
    Empty,
    /// A fresh lease for router execution after the caller commits.
    Ready {
        run_id: String,
        input_json: String,
        checkpoint_json: Option<String>,
        lease_generation: i64,
        graph_id: wamn_package::canonical_name::CanonicalName,
        graph_version: i32,
        workflow: Box<AdmittedWorkflow>,
    },
}

/// The workflow and execution identity fixed at admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedWorkflow {
    pub graph_hash: wamn_digest::Digest,
    pub execution_principal_id: wamn_identity_protocol::PrincipalId,
    pub execution_role: String,
    pub is_workflow_user: bool,
    pub depth: u32,
}

/// The composed outcome of one lease transaction, decided before COMMIT.
#[derive(Debug)]
pub enum LeaseTurn {
    /// The caller can commit and report this result.
    Leased(LeaseResult),
    /// The lease grant rolled back to its savepoint.
    /// The caller must commit the outer transaction to retain the attempt count.
    GrantRefused(LeaseError),
}
