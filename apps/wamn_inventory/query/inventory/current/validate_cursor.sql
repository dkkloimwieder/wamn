SELECT CASE WHEN NOT EXISTS (
    SELECT FROM inventory WHERE id = $1::text
) THEN 'cursor' END AS "invalid_field?";
