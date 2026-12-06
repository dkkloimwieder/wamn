SELECT document.id AS "id!",
       document.title AS "title!",
       document.archived AS "archived!",
       link.id AS "cursor!"
FROM issue_document AS link
JOIN document AS document ON document.id = link.document_id
WHERE link.issue_id = $1::uuid
  AND ($2::uuid IS NULL OR link.id > $2::uuid)
ORDER BY link.id
LIMIT 100;
