WITH RECURSIVE eligibility AS (
    SELECT CASE
        WHEN NOT EXISTS (SELECT FROM issue WHERE id = $1::uuid) THEN 'blocker_id'
        WHEN NOT EXISTS (SELECT FROM issue WHERE id = $2::uuid) THEN 'blocked_id'
    END AS missing_field
), reachable(id) AS (
    SELECT $2::uuid
    UNION
    SELECT dependency.blocked_id
    FROM issue_dependency AS dependency
    JOIN reachable ON dependency.blocker_id = reachable.id
), inserted AS (
    INSERT INTO issue_dependency (blocker_id, blocked_id)
    SELECT $1::uuid, $2::uuid
    FROM eligibility
    WHERE missing_field IS NULL
      AND NOT EXISTS (SELECT FROM reachable WHERE id = $1::uuid)
    RETURNING id
)
SELECT (SELECT id FROM inserted) AS "id?",
       missing_field AS "missing_field?",
       CASE missing_field
           WHEN 'blocker_id' THEN $1::uuid
           WHEN 'blocked_id' THEN $2::uuid
       END AS "missing_id?"
FROM eligibility;
