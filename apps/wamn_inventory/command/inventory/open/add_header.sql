INSERT INTO inv_trx (number, occurred_at, reason_id, memo)
SELECT $1::text, $2::timestamptz, reason.id, $4::text
FROM inv_trx_reason AS reason
WHERE reason.id = $3::integer AND reason.active
RETURNING inv_trx.id AS "id!", inv_trx.number AS "number!";
