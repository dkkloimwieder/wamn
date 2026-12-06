WITH deleted AS (
    DELETE FROM issue_file
    WHERE issue_id = $1::uuid AND file_id = $2::uuid
    RETURNING id
)
SELECT $1::uuid AS "issue_id!", (SELECT id FROM deleted) AS "id?";
