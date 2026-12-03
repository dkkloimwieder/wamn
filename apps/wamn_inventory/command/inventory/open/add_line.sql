WITH eligibility AS (
    SELECT unit.id AS stock_uom_id,
           CASE
               WHEN (item_state.code = 'active' AND item_class.inventory) IS NOT TRUE
                   THEN 'value.line[].item_id'
               WHEN $3::uuid IS NOT NULL AND (revision_state.code = 'active') IS NOT TRUE
                   THEN 'value.line[].item_revision_id'
               WHEN (location_state.code = 'active' AND facility_state.code = 'active') IS NOT TRUE
                   THEN 'value.line[].location_id'
               WHEN (NOT stock_type.composite) IS NOT TRUE THEN 'value.line[].type_id'
               WHEN stock_state.usable IS NOT TRUE THEN 'value.line[].status_id'
               WHEN unit.active IS NOT TRUE THEN 'value.line[].item_id'
               WHEN NOT ($7::text::numeric > 0 AND $7::text::numeric < 'Infinity') THEN 'value.line[].quantity'
           END AS invalid_field
    FROM (VALUES (1)) AS request(one)
    LEFT JOIN item AS product ON product.id = $2::uuid
    LEFT JOIN item_status AS item_state ON item_state.id = product.status_id
    LEFT JOIN item_type AS item_class ON item_class.id = product.type_id
    LEFT JOIN item_revision AS revision ON revision.id = $3::uuid AND revision.item_id = product.id
    LEFT JOIN item_revision_status AS revision_state ON revision_state.id = revision.status_id
    LEFT JOIN location AS place ON place.id = $4::uuid
    LEFT JOIN location_status AS location_state ON location_state.id = place.status_id
    LEFT JOIN facility AS site ON site.id = place.facility_id
    LEFT JOIN facility_status AS facility_state ON facility_state.id = site.status_id
    LEFT JOIN inventory_type AS stock_type ON stock_type.id = $5::integer
    LEFT JOIN inventory_status AS stock_state ON stock_state.id = $6::integer
    LEFT JOIN unit_of_measure AS unit ON unit.id = product.stock_uom_id
        AND unit.uom_type_id = product.uom_type_id
), opened AS (
    INSERT INTO inventory (id, item_id, item_revision_id, location_id, type_id, status_id, quantity, uom_id)
    SELECT $1::text, $2::uuid, $3::uuid, $4::uuid, $5::integer, $6::integer, $7::text::numeric, eligibility.stock_uom_id
    FROM eligibility
    WHERE eligibility.invalid_field IS NULL
    RETURNING inventory.id, inventory.item_id, inventory.item_revision_id, inventory.location_id,
              inventory.type_id, inventory.status_id, inventory.quantity, inventory.uom_id, inventory.row_version
), posted AS (
    INSERT INTO inv_trx_line (
        inv_trx_id, line_number, inventory_id, type_id, src_quantity, dst_quantity,
        dst_location_id, dst_status_id, dst_inventory_type_id, dst_item_revision_id
    )
    SELECT $8::uuid, $9::integer, opened.id,
           (SELECT effect_type.id FROM inv_trx_line_type AS effect_type WHERE effect_type.code = 'create'),
           0, opened.quantity, opened.location_id, opened.status_id, opened.type_id, opened.item_revision_id
    FROM opened
    RETURNING inv_trx_line.inventory_id
)
SELECT eligibility.invalid_field AS "invalid_field?",
       opened.id AS "id?",
       opened.item_id AS "item_id?",
       opened.item_revision_id AS "item_revision_id?",
       opened.location_id AS "location_id?",
       opened.type_id AS "type_id?",
       opened.status_id AS "status_id?",
       opened.quantity AS "quantity?",
       opened.uom_id AS "uom_id?",
       opened.row_version AS "row_version?"
FROM eligibility
LEFT JOIN posted ON posted.inventory_id = $1::text
LEFT JOIN opened ON opened.id = posted.inventory_id;
