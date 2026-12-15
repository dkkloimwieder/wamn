WITH requested AS MATERIALIZED (
    SELECT line.inventory_id COLLATE "C" AS inventory_id, line.expected_row_version, line.dst_location_id
    FROM jsonb_to_recordset($1::jsonb) AS line(inventory_id text, expected_row_version integer, dst_location_id uuid)
), request_check AS MATERIALIZED (
    SELECT CASE
               WHEN $2::integer IS NOT NULL AND NOT EXISTS (
                   SELECT 1 FROM inv_trx_reason AS reason WHERE reason.id = $2::integer AND reason.active
               ) THEN 'value.reason_id'
               WHEN EXISTS (SELECT 1 FROM requested GROUP BY inventory_id HAVING count(*) > 1)
                   THEN 'value.line[].inventory_id'
           END AS invalid_field
), locked AS MATERIALIZED (
    SELECT stock.id, stock.row_version, stock.quantity, stock.status_id, stock.location_id
    FROM inventory AS stock
    WHERE (SELECT invalid_field IS NULL FROM request_check)
      AND stock.id IN (SELECT request.inventory_id FROM requested AS request)
    ORDER BY stock.id
    FOR NO KEY UPDATE OF stock
), locked_destination AS MATERIALIZED (
    SELECT place.id, place.status_id, place.facility_id
    FROM location AS place
    -- Read every locked stock row before taking a location lock.
    WHERE (SELECT count(*) FROM locked) > 0
      AND place.id IN (SELECT request.dst_location_id FROM requested AS request)
    ORDER BY place.id
    FOR SHARE OF place
), checked AS MATERIALIZED (
    SELECT request.inventory_id, request.expected_row_version,
           stock.row_version AS observed_row_version, request.dst_location_id,
           CASE
               WHEN stock.id IS NULL OR stock.quantity <= 0 OR state.code = 'closed'
                   OR state.move IS NOT TRUE THEN 'value.line[].inventory_id'
               WHEN (destination_state.code = 'active' AND destination.facility_id = source.facility_id) IS NOT TRUE
                   THEN 'value.line[].dst_location_id'
           END AS invalid_field,
           request.dst_location_id <> stock.location_id AS changed
    FROM requested AS request
    LEFT JOIN locked AS stock ON stock.id = request.inventory_id
    LEFT JOIN inventory_status AS state ON state.id = stock.status_id
    LEFT JOIN location AS source ON source.id = stock.location_id
    LEFT JOIN locked_destination AS destination ON destination.id = request.dst_location_id
    LEFT JOIN location_status AS destination_state ON destination_state.id = destination.status_id
), stale AS (
    SELECT inventory_id, expected_row_version, observed_row_version
    FROM checked
    WHERE expected_row_version <> observed_row_version
    ORDER BY inventory_id
    LIMIT 1
), planned AS (
    SELECT min(invalid_field) AS invalid_field,
           jsonb_agg(
               jsonb_build_object('inventory_id', inventory_id, 'dst_location_id', dst_location_id)
               ORDER BY inventory_id
           ) FILTER (WHERE changed) AS changes
    FROM checked
)
SELECT CASE
           WHEN request_check.invalid_field IS NOT NULL THEN request_check.invalid_field
           WHEN stale.inventory_id IS NOT NULL THEN NULL
           WHEN planned.invalid_field IS NOT NULL THEN planned.invalid_field
           WHEN planned.changes IS NULL THEN 'value.line'
       END AS "invalid_field?",
       stale.inventory_id AS "stale_id?",
       stale.expected_row_version AS "expected_row_version?",
       stale.observed_row_version AS "observed_row_version?",
       planned.changes AS "changes?"
FROM request_check CROSS JOIN planned
LEFT JOIN stale ON true;
