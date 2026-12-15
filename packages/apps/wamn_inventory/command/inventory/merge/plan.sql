WITH requested AS MATERIALIZED (
    SELECT line.inventory_id COLLATE "C" AS inventory_id, line.expected_row_version
    FROM jsonb_to_recordset($1::jsonb) AS line(inventory_id text, expected_row_version integer)
), reason_check AS (
    SELECT $2::integer IS NULL OR EXISTS (
        SELECT 1 FROM inv_trx_reason AS reason WHERE reason.id = $2::integer AND reason.active
    ) AS valid
), locked AS MATERIALIZED (
    SELECT stock.id, stock.row_version, stock.quantity, stock.item_id, stock.item_revision_id,
           stock.uom_id, stock.location_id, stock.status_id, stock.type_id
    FROM inventory AS stock
    WHERE (SELECT valid FROM reason_check)
      AND stock.id IN (SELECT inventory_id FROM requested)
    ORDER BY stock.id
    FOR NO KEY UPDATE OF stock
), stale AS (
    SELECT request.inventory_id, request.expected_row_version, stock.row_version
    FROM requested AS request
    JOIN locked AS stock ON stock.id = request.inventory_id
    WHERE stock.row_version <> request.expected_row_version
    ORDER BY stock.id
    LIMIT 1
), eligibility AS (
    SELECT bool_and(
        stock.id IS NOT NULL AND destination.id IS NOT NULL
        AND stock.quantity > 0 AND state.code <> 'closed' AND state.merge IS TRUE
        AND (stock.item_id, stock.item_revision_id, stock.uom_id, stock.location_id, stock.status_id, stock.type_id)
            IS NOT DISTINCT FROM
            (destination.item_id, destination.item_revision_id, destination.uom_id, destination.location_id,
             destination.status_id, destination.type_id)
    ) AS eligible
    FROM requested AS request
    LEFT JOIN locked AS stock ON stock.id = request.inventory_id
    LEFT JOIN inventory_status AS state ON state.id = stock.status_id
    LEFT JOIN locked AS destination ON destination.id = $3::text
)
SELECT CASE
           WHEN NOT reason_check.valid THEN 'value.reason_id'
           WHEN stale.inventory_id IS NOT NULL THEN NULL
           WHEN eligibility.eligible IS NOT TRUE THEN 'value.line[].inventory_id'
       END AS "invalid_field?",
       stale.inventory_id AS "stale_id?",
       stale.expected_row_version AS "expected_row_version?",
       stale.row_version AS "observed_row_version?",
       CASE WHEN reason_check.valid AND stale.inventory_id IS NULL AND eligibility.eligible THEN (
           SELECT jsonb_agg(jsonb_build_object(
               'inventory_id', stock.id,
               'target_quantity', CASE WHEN stock.id = $3::text THEN (SELECT sum(quantity) FROM locked) ELSE 0 END,
               'dst_status_id', CASE WHEN stock.id = $3::text THEN stock.status_id
                                     ELSE (SELECT id FROM inventory_status WHERE code = 'closed') END
           ) ORDER BY stock.id)
           FROM locked AS stock
       ) END AS "changes?"
FROM reason_check CROSS JOIN eligibility
LEFT JOIN stale ON true;
