WITH deleted AS (
    DELETE FROM issue_dependency
    WHERE blocker_id = $1::uuid AND blocked_id = $2::uuid
    RETURNING id
), result AS (
    SELECT (SELECT id FROM deleted) AS id,
           NOT EXISTS (SELECT FROM issue WHERE id = $1::uuid) AS missing_blocker
)
SELECT id AS "id?",
       CASE WHEN missing_blocker THEN 'blocker_id' ELSE 'blocked_id' END AS "target_field!",
       CASE WHEN missing_blocker THEN $1::uuid ELSE $2::uuid END AS "target_id!"
FROM result;
