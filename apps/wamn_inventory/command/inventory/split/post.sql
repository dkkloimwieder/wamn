WITH header AS (
    INSERT INTO inv_trx (number, occurred_at, reason_id, memo)
    VALUES (platform.next_number('inv_trx'), $1::timestamptz, $2::integer, $3::text)
    RETURNING id, number
), prior AS MATERIALIZED (
    SELECT stock.id, stock.quantity, change.target_quantity, change.split_quantity
    FROM jsonb_to_record($4::jsonb) AS change(inventory_id text, target_quantity numeric, split_quantity numeric)
    JOIN inventory AS stock ON stock.id = change.inventory_id
), changed AS (
    UPDATE inventory AS stock
    SET quantity = prior.target_quantity,
        row_version = stock.row_version + 1
    FROM prior
    WHERE stock.id = prior.id
    RETURNING stock.id, stock.item_id, stock.item_revision_id, stock.location_id, stock.type_id,
              stock.status_id, stock.quantity, stock.uom_id, stock.row_version,
              prior.quantity AS src_quantity, prior.split_quantity
), opened AS (
    INSERT INTO inventory (id, item_id, item_revision_id, location_id, type_id, status_id, quantity, uom_id)
    SELECT platform.next_number('inventory'), changed.item_id, changed.item_revision_id, changed.location_id, changed.type_id,
           changed.status_id, changed.split_quantity, changed.uom_id
    FROM changed
    RETURNING id, item_id, item_revision_id, location_id, type_id, status_id, quantity, uom_id, row_version
), effects AS (
    SELECT id, item_id, item_revision_id, location_id, type_id, status_id, quantity, uom_id, row_version,
           src_quantity, location_id AS src_location_id, status_id AS src_status_id,
           type_id AS src_inventory_type_id, item_revision_id AS src_item_revision_id
    FROM changed
    UNION ALL
    SELECT id, item_id, item_revision_id, location_id, type_id, status_id, quantity, uom_id, row_version,
           0, NULL, NULL, NULL, NULL
    FROM opened
), posted AS (
    INSERT INTO inv_trx_line (
        inv_trx_id, line_number, inventory_id, type_id, ref, src_quantity, dst_quantity,
        src_location_id, dst_location_id, src_status_id, dst_status_id,
        src_inventory_type_id, dst_inventory_type_id, src_item_revision_id, dst_item_revision_id
    )
    SELECT header.id, row_number() OVER (ORDER BY effects.id)::integer, effects.id,
           (SELECT id FROM inv_trx_line_type WHERE code = 'split'), '1', effects.src_quantity, effects.quantity,
           effects.src_location_id, effects.location_id, effects.src_status_id, effects.status_id,
           effects.src_inventory_type_id, effects.type_id, effects.src_item_revision_id, effects.item_revision_id
    FROM effects CROSS JOIN header
    RETURNING inventory_id
)
SELECT header.id AS "transaction_id!", header.number AS "transaction_number!",
       effects.id AS "id!", effects.item_id AS "item_id!", effects.item_revision_id AS "item_revision_id?",
       effects.location_id AS "location_id!", effects.type_id AS "type_id!", effects.status_id AS "status_id!",
       effects.quantity AS "quantity!", effects.uom_id AS "uom_id!", effects.row_version AS "row_version!"
FROM posted
JOIN effects ON effects.id = posted.inventory_id
CROSS JOIN header
ORDER BY effects.id;
