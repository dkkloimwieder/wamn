WITH cursor_position AS (
    SELECT header.occurred_at, header.created_at, header.id, line.line_number
    FROM inv_trx_line AS line
    JOIN inv_trx AS header ON header.id = line.inv_trx_id
    WHERE line.id = $2::text::uuid
), page AS MATERIALIZED (
    SELECT line.id
    FROM inv_trx_line AS line
    JOIN inv_trx AS header ON header.id = line.inv_trx_id
    WHERE line.inventory_id = $1::text
      AND ($2::text::uuid IS NULL OR CASE WHEN $3::boolean THEN
          (header.occurred_at, header.created_at, header.id, line.line_number) <
              (SELECT cursor.occurred_at, cursor.created_at, cursor.id, cursor.line_number
               FROM cursor_position AS cursor)
      ELSE
          (header.occurred_at, header.created_at, header.id, line.line_number) >
              (SELECT cursor.occurred_at, cursor.created_at, cursor.id, cursor.line_number
               FROM cursor_position AS cursor)
      END)
    ORDER BY CASE WHEN $3::boolean THEN header.occurred_at END DESC,
             CASE WHEN $3::boolean THEN header.created_at END DESC,
             CASE WHEN $3::boolean THEN header.id END DESC,
             CASE WHEN $3::boolean THEN line.line_number END DESC,
             header.occurred_at, header.created_at, header.id, line.line_number
    LIMIT 100
)
SELECT effect.id AS "id!",
       effect.transaction_id AS "transaction_id!",
       effect.transaction_number AS "transaction_number!",
       effect.occurred_at AS "occurred_at!",
       effect.created_at AS "created_at!",
       effect.reason_id AS "reason_id?",
       effect.reason_code AS "reason_code?",
       effect.reason_name AS "reason_name?",
       effect.memo AS "memo?",
       effect.inventory_id AS "inventory_id!",
       effect.action_id AS "action_id!",
       effect.action AS "action!",
       effect.action_name AS "action_name!",
       effect.line_number AS "line_number!",
       effect.ref AS "ref?",
       effect.src_quantity AS "src_quantity!",
       effect.dst_quantity AS "dst_quantity!",
       effect.quantity_delta AS "quantity_delta!",
       effect.src_location_id AS "src_location_id?",
       effect.dst_location_id AS "dst_location_id?",
       effect.src_location_number AS "src_location_number?",
       effect.dst_location_number AS "dst_location_number?",
       effect.src_parent_inventory_id AS "src_parent_inventory_id?",
       effect.dst_parent_inventory_id AS "dst_parent_inventory_id?",
       effect.src_status_id AS "src_status_id?",
       effect.dst_status_id AS "dst_status_id?",
       effect.src_status_code AS "src_status_code?",
       effect.dst_status_code AS "dst_status_code?",
       effect.src_inventory_type_id AS "src_inventory_type_id?",
       effect.dst_inventory_type_id AS "dst_inventory_type_id?",
       effect.src_inventory_type_code AS "src_inventory_type_code?",
       effect.dst_inventory_type_code AS "dst_inventory_type_code?",
       effect.src_item_revision_id AS "src_item_revision_id?",
       effect.dst_item_revision_id AS "dst_item_revision_id?",
       effect.src_item_revision AS "src_item_revision?",
       effect.dst_item_revision AS "dst_item_revision?",
       effect.effect_memo AS "effect_memo?"
FROM page
JOIN inventory_ledger AS effect ON effect.id = page.id
ORDER BY effect.occurred_at, effect.created_at, effect.transaction_id, effect.line_number;
