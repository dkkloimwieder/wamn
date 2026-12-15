WITH RECURSIVE target AS MATERIALIZED (
    SELECT record.id, record.row_version, record.status_id,
           record.title, record.type_id, record.priority_id, record.description, record.acceptance_criteria,
           record.assignee_id, record.parent_id, record.app, record.scheduled_start_at, record.scheduled_end_at,
           record.actual_start_at, record.actual_end_at
    FROM issue AS record
    WHERE record.id = $1::uuid
    FOR UPDATE
), proposed AS (
    SELECT target.id, target.row_version,
           COALESCE($3::text, target.title) AS title,
           COALESCE($4::integer, target.type_id) AS type_id,
           COALESCE($5::integer, target.priority_id) AS priority_id,
           COALESCE($6::text, target.description) AS description,
           COALESCE($7::text, target.acceptance_criteria) AS acceptance_criteria,
           CASE WHEN $8::boolean THEN $9::uuid ELSE target.assignee_id END AS assignee_id,
           CASE WHEN $10::boolean THEN $11::uuid ELSE target.parent_id END AS parent_id,
           CASE WHEN $12::boolean THEN $13::text ELSE target.app END AS app,
           CASE WHEN $14::boolean THEN $15::timestamptz ELSE target.scheduled_start_at END AS scheduled_start_at,
           CASE WHEN $16::boolean THEN $17::timestamptz ELSE target.scheduled_end_at END AS scheduled_end_at,
           CASE WHEN $18::boolean THEN $19::timestamptz ELSE target.actual_start_at END AS actual_start_at,
           CASE WHEN $20::boolean THEN $21::timestamptz ELSE target.actual_end_at END AS actual_end_at
    FROM target
), parent_change AS (
    SELECT proposed.id, proposed.parent_id
    FROM proposed
    JOIN target USING (id)
    WHERE proposed.parent_id IS NOT NULL
      AND proposed.parent_id IS DISTINCT FROM target.parent_id
      AND target.row_version = $2::integer
), ancestors(id, parent_id) AS (
    SELECT parent.id, parent.parent_id
    FROM issue AS parent
    JOIN parent_change ON parent.id = parent_change.parent_id
    UNION
    SELECT parent.id, parent.parent_id
    FROM issue AS parent
    JOIN ancestors AS child ON parent.id = child.parent_id
), subtree(id, height) AS (
    SELECT parent_change.id, 1
    FROM parent_change
    UNION
    SELECT child.id, subtree.height + 1
    FROM subtree
    JOIN issue AS child ON child.parent_id = subtree.id
    WHERE subtree.height < 16
), eligibility AS (
    SELECT CASE
               WHEN target.id IS NULL THEN 'not_found'
               WHEN target.row_version <> $2::integer THEN 'stale_revision'
               WHEN status.content_required
                    AND NOT issue_has_content(proposed.description, proposed.acceptance_criteria)
                   THEN 'content_required'
               WHEN EXISTS (SELECT FROM ancestors WHERE ancestors.id = target.id)
                   THEN 'hierarchy_cycle'
               WHEN (SELECT count(*) FROM ancestors) + (SELECT max(subtree.height) FROM subtree) > 16
                   THEN 'hierarchy_too_deep'
           END AS refusal,
           target.row_version AS observed_row_version
    FROM (VALUES (1)) AS request(one)
    LEFT JOIN target ON TRUE
    LEFT JOIN proposed ON proposed.id = target.id
    LEFT JOIN issue_status AS status ON status.id = target.status_id
), edited AS (
    UPDATE issue AS record
    SET title = proposed.title,
        type_id = proposed.type_id,
        priority_id = proposed.priority_id,
        description = proposed.description,
        acceptance_criteria = proposed.acceptance_criteria,
        assignee_id = proposed.assignee_id,
        parent_id = proposed.parent_id,
        app = proposed.app,
        scheduled_start_at = proposed.scheduled_start_at,
        scheduled_end_at = proposed.scheduled_end_at,
        actual_start_at = proposed.actual_start_at,
        actual_end_at = proposed.actual_end_at,
        row_version = proposed.row_version + 1
    FROM proposed, target, eligibility
    WHERE record.id = proposed.id AND target.id = proposed.id AND eligibility.refusal IS NULL
      AND (target.title, target.type_id, target.priority_id, target.description, target.acceptance_criteria,
           target.assignee_id, target.parent_id, target.app, target.scheduled_start_at, target.scheduled_end_at,
           target.actual_start_at, target.actual_end_at)
          IS DISTINCT FROM
          (proposed.title, proposed.type_id, proposed.priority_id, proposed.description, proposed.acceptance_criteria,
           proposed.assignee_id, proposed.parent_id, proposed.app, proposed.scheduled_start_at, proposed.scheduled_end_at,
           proposed.actual_start_at, proposed.actual_end_at)
    RETURNING record.row_version
)
SELECT eligibility.refusal AS "refusal?", $1::uuid AS "id!",
       COALESCE(edited.row_version, eligibility.observed_row_version) AS "row_version?"
FROM eligibility
LEFT JOIN edited ON TRUE;
