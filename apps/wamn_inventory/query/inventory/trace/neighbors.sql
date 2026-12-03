WITH known AS MATERIALIZED (
    SELECT edge.own_effect_id, edge.other_effect_id
    FROM jsonb_to_recordset($4::jsonb) AS edge(own_effect_id uuid, other_effect_id uuid)
)
SELECT own.id AS "own_effect_id!",
       other.id AS "other_effect_id!",
       other.inventory_id AS "other_inventory_id!",
       (own.dst_quantity < own.src_quantity) AS "own_is_source!"
FROM inv_trx_line AS own
JOIN inv_trx_line_type AS action ON action.id = own.type_id
JOIN LATERAL (
    SELECT partner.id, partner.inventory_id
    FROM inventory_ledger AS partner
    WHERE partner.transaction_id = own.inv_trx_id
      AND partner.ref = own.ref
      AND partner.inventory_id <> own.inventory_id
      AND partner.action IN ('split', 'merge')
      AND CASE WHEN own.dst_quantity < own.src_quantity THEN partner.quantity_delta > 0
               ELSE partner.quantity_delta < 0 END
      AND NOT EXISTS (
          SELECT 1
          FROM known
          WHERE known.own_effect_id = own.id AND known.other_effect_id = partner.id
      )
    ORDER BY partner.id
    LIMIT ($3::integer + 1)
) AS other ON true
WHERE own.inventory_id = $1::text
  AND own.ref IS NOT NULL
  AND action.code IN ('split', 'merge')
  AND CASE $2::text
          WHEN 'forward' THEN own.dst_quantity < own.src_quantity
          WHEN 'backward' THEN own.dst_quantity > own.src_quantity
          WHEN 'between' THEN own.dst_quantity <> own.src_quantity
      END
ORDER BY own.ref, own.id, other.id
LIMIT ($3::integer + 1);
