SELECT CASE WHEN NOT EXISTS (
    SELECT FROM inv_trx_line WHERE inventory_id = $1::text AND id = $2::uuid
) THEN 'cursor' END AS "invalid_field?";
