SELECT (SELECT id FROM issue_position WHERE id = $1::uuid) AS "after_id?";
