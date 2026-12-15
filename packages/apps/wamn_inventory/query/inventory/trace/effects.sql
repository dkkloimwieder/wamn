WITH selected AS MATERIALIZED (
    SELECT candidate.id, reached.position
    FROM jsonb_array_elements_text($1::jsonb) WITH ORDINALITY AS reached(inventory_id, position)
    CROSS JOIN LATERAL (
        SELECT id
        FROM inv_trx_line
        WHERE inventory_id = reached.inventory_id
        ORDER BY id
        LIMIT ($2::integer + 1)
    ) AS candidate
    ORDER BY reached.position, candidate.id
    LIMIT ($2::integer + 1)
), excess AS (
    SELECT selected.id
    FROM selected
    ORDER BY selected.position, selected.id
    OFFSET $2::integer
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
       effect.effect_memo AS "effect_memo?",
       excess.id IS NOT NULL AS "over_limit!"
FROM selected
JOIN inventory_ledger AS effect ON effect.id = selected.id
LEFT JOIN excess ON excess.id = selected.id
ORDER BY effect.occurred_at, effect.created_at, effect.transaction_id, effect.line_number;
