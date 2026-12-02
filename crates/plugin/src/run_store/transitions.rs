//! Run state transitions that require a valid lease.
//!
//! Each transition locks the run and its queue entry by run ID. The queue
//! entry must have the supplied lease owner and generation and a live lease.

use sqlx::postgres::PgRow;
use std::sync::LazyLock;

use super::{CompletionResult, LeaseError, LeaseErrorType, row_value};
use crate::RunStatus;

/// Result of an attempt to complete a run under a lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalizeResult {
    Terminalized,
    RunTerminal(RunStatus),
    LeaseLost,
    NotFound,
}

impl TerminalizeResult {
    fn from_parts(code: &str, run_status: &str) -> Option<TerminalizeResult> {
        match code {
            "terminalized" => Some(TerminalizeResult::Terminalized),
            "run-terminal" => Some(TerminalizeResult::RunTerminal(RunStatus::from_sql(
                run_status,
            )?)),
            "lease-lost" => Some(TerminalizeResult::LeaseLost),
            "not-found" => Some(TerminalizeResult::NotFound),
            _ => None,
        }
    }
}

pub(super) fn decode_terminalization(row: &PgRow) -> Result<CompletionResult, LeaseError> {
    let code: String = row_value(row, 0, "terminalization result")?;
    let status: Option<String> = row_value(row, 1, "terminalization run status")?;
    let result = TerminalizeResult::from_parts(&code, status.as_deref().unwrap_or_default())
        .ok_or_else(|| {
            LeaseError::new(
                LeaseErrorType::Contract,
                "decode production terminalization",
                format!("unknown or incomplete result {code:?}"),
            )
        })?;
    Ok(match result {
        TerminalizeResult::Terminalized => CompletionResult::Terminalized,
        TerminalizeResult::RunTerminal(status) => CompletionResult::AlreadyTerminal(status),
        TerminalizeResult::LeaseLost => CompletionResult::LeaseLost,
        TerminalizeResult::NotFound => CompletionResult::NotFound,
    })
}

static LEASE_CHECK_PREFIX: LazyLock<String> = LazyLock::new(|| {
    format!(
        "\
WITH input AS ( \
    SELECT $1::text AS run_id, $2::text AS lease_owner, $3::bigint AS lease_generation \
), \
locked_run AS MATERIALIZED ( \
    SELECT r.* FROM run AS r, input AS i \
     WHERE r.run_id = i.run_id \
     FOR UPDATE OF r \
), \
locked_queue AS MATERIALIZED ( \
    SELECT q.* FROM run_queue AS q \
      JOIN locked_run AS r \
        ON r.run_id = q.run_id \
     FOR UPDATE OF q \
), \
authority AS ( \
    SELECT CASE \
             WHEN r.run_id IS NULL THEN 'not-found' \
             WHEN r.status IN ('{completed}', '{failed}', '{infrastructure_failure}') \
               THEN 'run-terminal' \
             WHEN q.run_id IS NULL \
               OR q.lease_owner IS DISTINCT FROM i.lease_owner \
               OR q.lease_generation IS DISTINCT FROM i.lease_generation \
               OR q.lease_expires_at IS NULL OR q.lease_expires_at <= clock_timestamp() \
               THEN 'lease-lost' \
             ELSE 'ready' \
           END AS result_code, \
           r.run_id, r.status \
      FROM input AS i \
      LEFT JOIN locked_run AS r ON true \
      LEFT JOIN locked_queue AS q ON true \
)",
        completed = RunStatus::Completed.as_sql(),
        failed = RunStatus::Failed.as_sql(),
        infrastructure_failure = RunStatus::InfrastructureFailure.as_sql()
    )
});

/// Store the Response checkpoint with the same lease check as terminalization.
/// Parameters are run ID, lease owner, lease generation, and JSON text.
pub(super) static CHECKPOINT_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{prefix}, recorded AS ( \
             UPDATE run AS r SET state_json = $4::text::jsonb \
               FROM authority AS a WHERE a.result_code = 'ready' \
                AND r.run_id = a.run_id \
                AND (r.state_json IS NULL OR r.state_json = $4::text::jsonb) \
             RETURNING r.run_id \
         ) \
         SELECT CASE \
                  WHEN a.result_code <> 'ready' THEN a.result_code \
                  WHEN EXISTS (SELECT 1 FROM recorded) THEN 'recorded' \
                  ELSE 'checkpoint-differs' \
                END AS result_code \
           FROM authority AS a",
        prefix = *LEASE_CHECK_PREFIX,
    )
});

/// Take the first durable terminal result and remove its queue row atomically.
///
/// Parameters are run ID, lease owner, lease generation, terminal status,
/// terminal reason, result JSON text, failure type, and terminal timestamp.
///
/// The queue lease authorizes the transition.
pub(super) static TERMINALIZE_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{prefix}, \
         terminalized AS ( \
             UPDATE run AS r \
                SET status = $4, terminal_reason = $5, \
                    result_json = $6::text::jsonb, fail_type = $7, \
                    updated_at = $8::timestamptz \
               FROM authority AS c \
              WHERE c.result_code = 'ready' \
                AND r.run_id = c.run_id \
             RETURNING r.run_id, r.status \
         ), \
         dequeued AS ( \
             DELETE FROM run_queue AS q USING terminalized AS t \
              WHERE q.run_id = t.run_id \
         ) \
         SELECT CASE WHEN t.run_id IS NOT NULL THEN 'terminalized' ELSE c.result_code END \
                    AS result_code, \
                COALESCE(t.status, c.status) AS run_status \
           FROM authority AS c LEFT JOIN terminalized AS t ON true",
        prefix = *LEASE_CHECK_PREFIX,
    )
});
