//! Run statuses and failure types stored in PostgreSQL.
//!
//! `as_sql` and `from_sql` map each variant to its text value in
//! `deploy/sql/run-state.sql`.

/// A run starts in `Running` at admission. The run store marks it
/// `InfrastructureFailure` if it spends its retry budget without reporting back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    Completed,
    Failed,
    InfrastructureFailure,
}

impl RunStatus {
    pub const ALL: [RunStatus; 4] = [
        RunStatus::Running,
        RunStatus::Completed,
        RunStatus::Failed,
        RunStatus::InfrastructureFailure,
    ];

    pub fn as_sql(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::InfrastructureFailure => "infrastructure-failure",
        }
    }

    pub fn from_sql(s: &str) -> Option<RunStatus> {
        RunStatus::ALL.into_iter().find(|v| v.as_sql() == s)
    }
}

/// Why a run failed, including engine failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailType {
    Terminal,
    RetryExhausted,
    InvalidInput,
    /// The run spent its node execution budget without terminating.
    RunawayBudget,
    /// A referenced flow name could not be resolved in the pinned release.
    UnresolvableName,
    /// A resolved artifact belongs to a different revision.
    ForeignRevision,
}

impl FailType {
    pub const ALL: [FailType; 6] = [
        FailType::Terminal,
        FailType::RetryExhausted,
        FailType::InvalidInput,
        FailType::RunawayBudget,
        FailType::UnresolvableName,
        FailType::ForeignRevision,
    ];

    pub fn as_sql(self) -> &'static str {
        match self {
            FailType::Terminal => "terminal",
            FailType::RetryExhausted => "retry-exhausted",
            FailType::InvalidInput => "invalid-input",
            FailType::RunawayBudget => "runaway-budget",
            FailType::UnresolvableName => "unresolvable-name",
            FailType::ForeignRevision => "foreign-revision",
        }
    }

    pub fn from_sql(s: &str) -> Option<FailType> {
        FailType::ALL.into_iter().find(|v| v.as_sql() == s)
    }
}
