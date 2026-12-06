WITH RECURSIVE parents(id, parent_id) AS (
    SELECT parent.id, parent.parent_id
    FROM issue AS parent
    WHERE parent.id = $8::uuid
    UNION
    SELECT parent.id, parent.parent_id
    FROM issue AS parent
    JOIN parents AS child ON child.parent_id = parent.id
), eligibility AS (
    SELECT CASE
               WHEN $8::uuid IS NOT NULL AND count(*) = 0 THEN 'invalid_reference'
               WHEN count(*) >= 16 THEN 'hierarchy_too_deep'
           END AS refusal
    FROM parents
), opened AS (
    INSERT INTO issue (
        number, title, type_id, status_id, priority_id, description, acceptance_criteria,
        assignee_id, parent_id, app, scheduled_start_at, scheduled_end_at, actual_start_at, actual_end_at
    )
    SELECT $1::text, $2::text, $3::integer,
           (SELECT status.id FROM issue_status AS status WHERE status.code = 'backlog'),
           COALESCE($6::integer, (SELECT priority.id FROM issue_priority AS priority WHERE priority.code = 'normal')),
           COALESCE($4::text, ''), COALESCE($5::text, ''), $7::uuid, $8::uuid,
           $9::text, $10::timestamptz, $11::timestamptz, $12::timestamptz, $13::timestamptz
    FROM eligibility
    WHERE eligibility.refusal IS NULL
    RETURNING issue.id, issue.number, issue.row_version
), positioned AS (
    INSERT INTO issue_position (id, position)
    SELECT opened.id, COALESCE((SELECT max(rank.position) FROM issue_position AS rank), 0) + 1
    FROM opened
)
SELECT eligibility.refusal AS "refusal?",
       opened.id AS "id?", opened.number AS "number?", opened.row_version AS "row_version?"
FROM eligibility
LEFT JOIN opened ON TRUE;
