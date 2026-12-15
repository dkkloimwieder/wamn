WITH deleted AS (
    DELETE FROM issue_document
    WHERE issue_id = $1::uuid AND document_id = $2::uuid
    RETURNING id
)
SELECT $1::uuid AS "issue_id!", (SELECT id FROM deleted) AS "id?";
