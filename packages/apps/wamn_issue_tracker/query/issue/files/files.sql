SELECT link.file_id AS "file_id!",
       link.created_at AS "created_at!",
       link.created_by AS "created_by!",
       link.id AS "cursor!"
FROM issue_file AS link
WHERE link.issue_id = $1::uuid
  AND ($2::uuid IS NULL OR link.id > $2::uuid)
ORDER BY link.id
LIMIT 100;
