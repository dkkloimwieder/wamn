WITH reason_check AS (
    SELECT $4::integer IS NULL OR EXISTS (
        SELECT 1 FROM inv_trx_reason AS reason WHERE reason.id = $4::integer AND reason.active
    ) AS valid
), locked AS MATERIALIZED (
    SELECT stock.id, stock.row_version, stock.quantity, stock.status_id
    FROM inventory AS stock
    WHERE stock.id = $1::text AND (SELECT valid FROM reason_check)
    FOR NO KEY UPDATE OF stock
), checked AS (
    SELECT stock.id, stock.quantity, stock.row_version,
           stock.row_version <> $2::integer AS stale,
           CASE
               WHEN NOT reason_check.valid THEN 'value.reason_id'
               WHEN stock.row_version <> $2::integer THEN NULL
               WHEN stock.id IS NULL OR state.code = 'closed' OR state.split IS NOT TRUE
                   THEN 'value.inventory_id'
               WHEN NOT ($3::numeric > 0 AND $3::numeric < stock.quantity)
                   THEN 'value.split_quantity'
           END AS invalid_field
    FROM reason_check
    LEFT JOIN locked AS stock ON true
    LEFT JOIN inventory_status AS state ON state.id = stock.status_id
)
SELECT invalid_field AS "invalid_field?",
       CASE WHEN stale THEN id END AS "stale_id?",
       CASE WHEN stale THEN $2::integer END AS "expected_row_version?",
       CASE WHEN stale THEN row_version END AS "observed_row_version?",
       CASE WHEN stale IS FALSE AND invalid_field IS NULL THEN
           jsonb_build_object('inventory_id', id, 'target_quantity', quantity - $3::numeric, 'split_quantity', $3::numeric)
       END AS "changes?"
FROM checked;
