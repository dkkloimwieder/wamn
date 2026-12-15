SELECT stock.id AS "id!",
       stock.item_id AS "item_id!",
       stock.item_number AS "item_number!",
       stock.status_id AS "status_id!",
       stock.status_code AS "status_code!",
       stock.quantity AS "quantity!"
FROM jsonb_array_elements_text($1::jsonb) AS reached(inventory_id)
JOIN inventory_current AS stock ON stock.id = reached.inventory_id;
