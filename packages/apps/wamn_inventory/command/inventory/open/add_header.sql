INSERT INTO inv_trx (number, occurred_at, reason_id, memo)
SELECT platform.next_number('inv_trx'), $1::timestamptz, reason.id, $3::text
FROM inv_trx_reason AS reason
WHERE reason.id = $2::integer AND reason.active
RETURNING inv_trx.id AS "id!", inv_trx.number AS "number!";
