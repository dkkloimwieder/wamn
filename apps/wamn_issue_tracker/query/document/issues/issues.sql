SELECT issue.id AS "id!",
       issue.number AS "number!",
       issue.title AS "title!",
       link.id AS "cursor!"
FROM issue_document AS link
JOIN issue AS issue ON issue.id = link.issue_id
WHERE link.document_id = $1::uuid
  AND ($2::uuid IS NULL OR link.id > $2::uuid)
ORDER BY link.id
LIMIT 100;
