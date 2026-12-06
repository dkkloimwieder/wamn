WITH target AS MATERIALIZED (
    SELECT record.id, record.row_version, record.status_id, record.description, record.acceptance_criteria
    FROM issue AS record
    WHERE record.id = $1::uuid
    FOR UPDATE
), eligibility AS (
    SELECT CASE
               WHEN target.id IS NULL THEN 'not_found'
               WHEN target.row_version <> $2::integer THEN 'stale_revision'
               WHEN status.id IS NULL THEN 'invalid_reference'
               WHEN status.content_required
                    AND NOT issue_has_content(target.description, target.acceptance_criteria)
                   THEN 'content_required'
           END AS refusal,
           target.row_version AS observed_row_version
    FROM (VALUES (1)) AS request(one)
    LEFT JOIN target ON TRUE
    LEFT JOIN issue_status AS status ON status.id = $3::integer
), changed AS (
    UPDATE issue AS record
    SET status_id = $3::integer, row_version = target.row_version + 1
    FROM target, eligibility
    WHERE record.id = target.id AND eligibility.refusal IS NULL
      AND target.status_id <> $3::integer
    RETURNING record.row_version
)
SELECT eligibility.refusal AS "refusal?", $1::uuid AS "id!",
       COALESCE(changed.row_version, eligibility.observed_row_version) AS "row_version?"
FROM eligibility
LEFT JOIN changed ON TRUE;
