WITH candidates AS MATERIALIZED (
    SELECT line.id, line.ref, line.type_id, line.src_quantity, line.dst_quantity
    FROM inv_trx_line AS line
    WHERE line.inventory_id = $1::text
      AND line.ref IS NOT NULL
    ORDER BY line.ref, line.id
    LIMIT ($4::integer + 1)
), inspected AS MATERIALIZED (
    SELECT candidates.id, candidates.type_id, candidates.src_quantity, candidates.dst_quantity
    FROM candidates
    ORDER BY candidates.ref, candidates.id
    LIMIT $4::integer
), neighbors AS (
    SELECT own.id AS own_effect_id,
           other.id AS other_effect_id,
           other.inventory_id AS other_inventory_id
    FROM inspected
    JOIN inventory_ledger AS own ON own.id = inspected.id
    JOIN inv_trx_line_type AS action ON action.id = inspected.type_id
    JOIN LATERAL (
        SELECT partner.id, partner.inventory_id
        FROM inventory_ledger AS partner
        WHERE partner.transaction_id = own.transaction_id
          AND partner.ref = own.ref
          AND partner.inventory_id <> own.inventory_id
          AND partner.action IN ('split', 'merge')
          AND CASE WHEN $2::boolean THEN partner.quantity_delta < 0
                   ELSE partner.quantity_delta > 0 END
        ORDER BY partner.id
        LIMIT ($3::integer + 1)
    ) AS other ON true
    WHERE action.code IN ('split', 'merge')
      AND CASE WHEN $2::boolean THEN inspected.dst_quantity > inspected.src_quantity
               ELSE inspected.dst_quantity < inspected.src_quantity END
    ORDER BY own.id, other.id
    LIMIT ($3::integer + 1)
)
SELECT scan.more_candidates AS "more_candidates!",
       neighbors.own_effect_id AS "own_effect_id?",
       neighbors.other_effect_id AS "other_effect_id?",
       neighbors.other_inventory_id AS "other_inventory_id?"
FROM (SELECT count(*) > $4::integer AS more_candidates FROM candidates) AS scan
LEFT JOIN neighbors ON true
ORDER BY neighbors.own_effect_id, neighbors.other_effect_id;
