WITH inserted AS (
    INSERT INTO issue_document (issue_id, document_id)
    SELECT issue.id, $2::uuid
    FROM issue AS issue
    WHERE issue.id = $1::uuid
    RETURNING id
)
SELECT $1::uuid AS "issue_id!", (SELECT id FROM inserted) AS "id?";
