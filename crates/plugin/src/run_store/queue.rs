//! Parameterized SQL for the durable global FIFO queue.
//!
//! Identifiers are static, runtime values are bound, and table names remain
//! unqualified so the host-injected transaction `search_path` selects the run
//! plane. The production lease is deliberately split into small statements
//! composed by one host-owned transaction: lock and replace the expired lease.

use std::sync::LazyLock;

use crate::RunStatus;

/// Lock the oldest expired lease for this application.
pub(super) fn select_production_lease_sql() -> &'static str {
    "SELECT q.run_id, r.input_json::text, r.graph_id, r.graph_version, \
            r.graph_hash, r.execution_principal_id, r.execution_role, \
            r.state_json::text, r.event_root_run_id, r.event_depth \
       FROM run_queue AS q JOIN run AS r USING (run_id) \
      WHERE r.package_id = $1 AND r.env = $2 \
        AND q.lease_expires_at <= clock_timestamp() AND q.attempts < q.max_attempts \
      ORDER BY q.available_at, q.run_id \
      LIMIT 1 FOR UPDATE OF r, q SKIP LOCKED"
}

/// Count an expired lease against the shared retry budget.
///
/// `$1` is the selected run id. This is deliberately its OWN statement, taken
/// BEFORE the lease grant and OUTSIDE the grant's subtransaction: the grant can
/// abort (a database guard on the queue row refuses the write), and an increment
/// that shared the aborted statement rolled back with it — so the run could
/// never reach `max_attempts`, the janitor could never reap it, and it stayed
/// the FIFO head forever (wamn-0h0g.15.69).
///
pub(super) fn advance_lease_attempts_sql() -> &'static str {
    "UPDATE run_queue SET attempts = attempts + 1 WHERE run_id = $1 RETURNING attempts"
}

/// Replace the expired lease selected under the run and queue locks.
pub(super) fn grant_production_lease_sql() -> &'static str {
    "UPDATE run_queue AS q SET lease_owner = $2, \
           lease_expires_at = clock_timestamp() + ($3::bigint * interval '1 millisecond'), \
           lease_generation = q.lease_generation + 1 \
      WHERE q.run_id = $1 RETURNING lease_generation"
}

/// Extend a live production lease if its owner and generation match.
///
/// Params: run id, host-injected lease owner, lease generation, TTL
/// milliseconds. If the query returns no row, the caller lost the lease.
/// The caller must stop the current router walk without another run-store access.
pub(super) fn renew_production_lease_sql() -> &'static str {
    "UPDATE run_queue AS q \
        SET lease_expires_at = clock_timestamp() \
            + ($4::bigint * interval '1 millisecond') \
      WHERE q.run_id = $1 \
        AND q.lease_owner = $2 \
        AND q.lease_generation = $3 \
        AND q.lease_expires_at > clock_timestamp() \
      RETURNING q.lease_expires_at"
}

/// Lock one expired run that has used all its attempts.
///
/// Bind the application and the environment.
pub(super) static SELECT_EXHAUSTED_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT q.run_id, selected_run.graph_id, selected_run.graph_version \
           FROM run_queue AS q \
           JOIN run AS selected_run \
             ON selected_run.run_id = q.run_id \
          WHERE selected_run.package_id = $1 \
            AND selected_run.env = $2 \
            AND q.lease_expires_at <= now() \
            AND q.attempts >= q.max_attempts \
            AND selected_run.status = '{running}' \
          ORDER BY q.available_at, q.run_id \
          FOR UPDATE OF selected_run, q SKIP LOCKED \
          LIMIT 1",
        running = RunStatus::Running.as_sql(),
    )
});

/// Mark one already locked exhausted run and dequeue it.
///
/// Bind the run ID, failure JSON, and terminal timestamp.
pub(super) static TERMINALIZE_EXHAUSTED_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH updated AS ( \
            UPDATE run AS r \
            SET status = '{status}', terminal_reason = '{status}', \
                result_json = $2::text::jsonb, \
                updated_at = $3::timestamptz \
           WHERE r.run_id = $1 \
             AND r.status = '{running}' \
           RETURNING r.run_id, r.status \
         ), \
         dequeued AS ( \
             DELETE FROM run_queue AS q USING updated \
              WHERE q.run_id = updated.run_id \
              RETURNING q.run_id \
         ) \
         SELECT updated.status FROM updated \
          WHERE EXISTS (SELECT 1 FROM dequeued)",
        status = RunStatus::InfrastructureFailure.as_sql(),
        running = RunStatus::Running.as_sql(),
    )
});
