use super::escape_literal;

/// Delete one batch of expired prefixes and advance the watermark.
///
/// `$1` is the retention in days. `$2` limits the batch size.
/// Select entries in position order within each row to preserve its prefix.
pub(super) fn prune_history_sql(table: &str) -> String {
    format!(
        "WITH removed AS (DELETE FROM {table} AS entry \
          USING (SELECT candidate.row_key, candidate.position FROM {table} AS candidate \
                 CROSS JOIN (SELECT transaction_timestamp() - make_interval(days => $1) AS at) AS cutoff \
                 WHERE candidate.changed_at < cutoff.at \
                   AND NOT EXISTS (SELECT FROM {table} AS earlier \
                                    WHERE earlier.row_key = candidate.row_key \
                                      AND earlier.position < candidate.position \
                                      AND earlier.changed_at >= cutoff.at) \
                 ORDER BY candidate.row_key, candidate.position LIMIT $2) AS expired \
          WHERE (entry.row_key, entry.position) = (expired.row_key, expired.position) \
          RETURNING entry.transaction_id), \
          watermark AS (INSERT INTO wamn_history.pruning_watermark AS current \
                         (history_table, transaction_id) \
                       SELECT {table_literal}::regclass, max(transaction_id) FROM removed \
                       HAVING count(*) > 0 \
                       ON CONFLICT (history_table) DO UPDATE \
                         SET transaction_id = greatest(current.transaction_id, EXCLUDED.transaction_id)) \
          SELECT count(*) FROM removed",
        table_literal = escape_literal(table),
    )
}
