SELECT stock.id AS "id!",
       stock.item_id AS "item_id!",
       stock.item_number AS "item_number!",
       stock.item_name AS "item_name!",
       stock.item_revision_id AS "item_revision_id?",
       stock.item_revision AS "item_revision?",
       stock.facility_id AS "facility_id!",
       stock.facility_number AS "facility_number!",
       stock.facility_name AS "facility_name!",
       stock.location_id AS "location_id!",
       stock.location_number AS "location_number!",
       stock.location_name AS "location_name?",
       stock.quantity AS "quantity!",
       stock.uom_id AS "uom_id!",
       stock.uom_code AS "uom_code!",
       stock.uom_name AS "uom_name!",
       stock.type_id AS "type_id!",
       stock.type_code AS "type_code!",
       stock.type_name AS "type_name!",
       stock.status_id AS "status_id!",
       stock.status_code AS "status_code!",
       stock.status_name AS "status_name!",
       stock.available AS "available!",
       stock.row_version AS "row_version!",
       stock.id AS "cursor!"
FROM inventory_current AS stock
WHERE ($1::text IS NULL OR stock.id = $1::text)
  AND ($2::uuid IS NULL OR stock.item_id = $2::uuid)
  AND ($3::uuid IS NULL OR stock.facility_id = $3::uuid)
  AND ($4::uuid IS NULL OR stock.location_id = $4::uuid)
  AND ($5::integer IS NULL OR stock.status_id = $5::integer)
  AND ($6::text IS NULL OR (stock.created_at, stock.id) > (
      SELECT previous.created_at, previous.id
      FROM inventory AS previous
      WHERE previous.id = $6::text
  ))
ORDER BY stock.created_at, stock.id
LIMIT 100;
