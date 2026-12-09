WITH header AS (
    INSERT INTO inv_trx (number, occurred_at, reason_id, memo)
    VALUES (platform.next_number('inv_trx'), $1::timestamptz, $2::integer, $3::text)
    RETURNING id, number
), prior AS MATERIALIZED (
    SELECT stock.id, stock.quantity, stock.location_id, stock.status_id, change.target_quantity, change.dst_status_id
    FROM jsonb_to_recordset($4::jsonb) AS change(inventory_id text, target_quantity numeric, dst_status_id integer)
    JOIN inventory AS stock ON stock.id = change.inventory_id
), changed AS (
    UPDATE inventory AS stock
    SET quantity = change.target_quantity,
        status_id = change.dst_status_id,
        row_version = stock.row_version + 1
    FROM prior AS change
    WHERE stock.id = change.id
    RETURNING stock.id, stock.item_id, stock.item_revision_id, stock.location_id, stock.type_id,
              stock.status_id, stock.quantity, stock.uom_id, stock.row_version,
              change.quantity AS src_quantity, change.location_id AS src_location_id,
              change.status_id AS src_status_id
), posted AS (
    INSERT INTO inv_trx_line (
        inv_trx_id, line_number, inventory_id, type_id, ref, src_quantity, dst_quantity,
        src_location_id, dst_location_id, src_status_id, dst_status_id,
        src_inventory_type_id, dst_inventory_type_id, src_item_revision_id, dst_item_revision_id
    )
    SELECT header.id, row_number() OVER (ORDER BY changed.id)::integer, changed.id,
           (SELECT id FROM inv_trx_line_type WHERE code = 'merge'), '1', changed.src_quantity, changed.quantity,
           changed.src_location_id, changed.location_id, changed.src_status_id, changed.status_id,
           changed.type_id, changed.type_id, changed.item_revision_id, changed.item_revision_id
    FROM changed CROSS JOIN header
    RETURNING inventory_id
)
SELECT header.id AS "transaction_id!", header.number AS "transaction_number!",
       changed.id AS "id!", changed.item_id AS "item_id!", changed.item_revision_id AS "item_revision_id?",
       changed.location_id AS "location_id!", changed.type_id AS "type_id!", changed.status_id AS "status_id!",
       changed.quantity AS "quantity!", changed.uom_id AS "uom_id!", changed.row_version AS "row_version!"
FROM posted
JOIN changed ON changed.id = posted.inventory_id
CROSS JOIN header
ORDER BY changed.id;
