//! SQL for record history and write log retention.
//!
//! A relation keeps its log entries for n whole days when its
//! `wamn_record_history_log` trigger argument is `P<n>D`. `pg_trigger` is the one
//! retention source. Pruning reads it to find the history tables to prune.
//! The maintenance loop also expires write log claims after 30 days.

/// The shared transaction advisory lock of the retention verb and of the
/// apply-package trigger reconciliation.
///
/// PostgreSQL keys an advisory lock by database, so one name serves every
/// database. A retention change cannot land between the read of the verb and
/// its delete.
pub(crate) const AUDIT_RETENTION_LOCK_KEY: &str = "wamn.audit-retention";

/// Take the lock named by `$1` for the current retention transaction.
pub const AUDIT_RETENTION_LOCK_SQL: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))";

/// Expire up to `$1` claims older than 30 days in UTC.
pub const WRITE_LOG_RETENTION_SQL: &str = "DELETE FROM platform.write_log AS claim \
    USING (SELECT operation, idempotency_key FROM platform.write_log \
           WHERE created_at < transaction_timestamp() - interval '720 hours' \
           ORDER BY created_at LIMIT $1) AS expired \
    WHERE (claim.operation, claim.idempotency_key) = (expired.operation, expired.idempotency_key)";

/// The optional write log target in databases that install the application schema.
pub const WRITE_LOG_RETENTION_TARGET_SQL: &str = "SELECT 'platform'::text AS schema_name, \
    'write_log'::text AS history_name WHERE to_regclass('platform.write_log') IS NOT NULL";

/// The next relation whose log keeps its entries for n days.
///
/// The query reads every `wamn_record_history_log` trigger that runs a
/// `wamn_history` function with the one argument `P<n>D` on a relation that
/// has its history table. A platform relation runs the shared
/// `wamn_history.log_row_change`. A package relation runs its generated log
/// function. The query uses byte order for the schema and relation names.
/// An `unlimited` argument returns no row. The query reads catalogs only, so it
/// runs in a database that has no `wamn_history` schema.
pub const AUDIT_RETENTION_TARGETS_SQL: &str = r#"
SELECT log.schema_name, log.relation_name, log.history_name, log.days
  FROM (
        SELECT namespace.nspname::text AS schema_name,
               relation.relname::text AS relation_name,
               relation.relnamespace,
               relation.relname::text || '_history' AS history_name,
               substring(pg_catalog.encode(trigger.tgargs, 'escape')
                         FROM '^P([1-9][0-9]*)D\\000$') AS days
          FROM pg_catalog.pg_trigger AS trigger
          JOIN pg_catalog.pg_class AS relation ON relation.oid = trigger.tgrelid
          JOIN pg_catalog.pg_namespace AS namespace ON namespace.oid = relation.relnamespace
          JOIN pg_catalog.pg_proc AS routine ON routine.oid = trigger.tgfoid
          JOIN pg_catalog.pg_namespace AS routine_namespace
            ON routine_namespace.oid = routine.pronamespace
         WHERE NOT trigger.tgisinternal
           AND trigger.tgname = $1
           AND trigger.tgnargs = 1
           AND routine_namespace.nspname = 'wamn_history'
       ) AS log
 WHERE log.days IS NOT NULL
   AND ($2::text IS NULL OR
        (log.schema_name COLLATE "C", log.relation_name COLLATE "C") > ($2::text, $3::text))
   AND EXISTS (SELECT FROM pg_catalog.pg_class AS history
                WHERE history.relnamespace = log.relnamespace
                  AND history.relname = log.history_name
                  AND history.relkind = 'r')
 ORDER BY log.schema_name COLLATE "C", log.relation_name COLLATE "C"
 LIMIT 1
"#;
