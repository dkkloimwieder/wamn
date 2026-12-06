WITH anchor AS (
    SELECT CASE WHEN $16::boolean THEN priority.sort_order ELSE 0 END AS priority_order,
           rank.position, rank.id
    FROM issue_position AS rank
    JOIN issue ON issue.id = rank.id
    JOIN issue_priority AS priority ON priority.id = issue.priority_id
    WHERE rank.id = $17::text::uuid
)
SELECT issue.id AS "id!",
       issue.number AS "number!",
       issue.title AS "title!",
       issue_type.code AS "type_code!",
       issue_type.name AS "type_name!",
       status.code AS "status_code!",
       status.name AS "status_name!",
       priority.code AS "priority_code!",
       priority.name AS "priority_name!",
       issue.app AS "app?",
       issue.assignee_id AS "assignee_id?",
       issue.parent_id AS "parent_id?",
       parent.number AS "parent_number?",
       issue.scheduled_start_at AS "scheduled_start_at?",
       issue.scheduled_end_at AS "scheduled_end_at?",
       issue.actual_start_at AS "actual_start_at?",
       issue.actual_end_at AS "actual_end_at?",
       children.open_count AS "open_child_count!",
       children.done_count AS "done_child_count!",
       children.cancelled_count AS "cancelled_child_count!",
       blockers.unsatisfied_count AS "unsatisfied_blocker_count!",
       issue.row_version AS "row_version!",
       issue.id::text AS "cursor!"
FROM issue_position AS rank
JOIN issue ON issue.id = rank.id
JOIN issue_type ON issue_type.id = issue.type_id
JOIN issue_status AS status ON status.id = issue.status_id
JOIN issue_priority AS priority ON priority.id = issue.priority_id
LEFT JOIN issue AS parent ON parent.id = issue.parent_id
CROSS JOIN LATERAL (
    SELECT count(*) AS total,
           count(*) FILTER (WHERE NOT child_status.closed) AS open_count,
           count(*) FILTER (WHERE child_status.completed) AS done_count,
           count(*) FILTER (WHERE child_status.closed AND NOT child_status.completed) AS cancelled_count
    FROM issue AS child
    JOIN issue_status AS child_status ON child_status.id = child.status_id
    WHERE child.parent_id = issue.id
) AS children
CROSS JOIN LATERAL (
    SELECT count(*) AS unsatisfied_count
    FROM issue_dependency AS dependency
    JOIN issue AS blocker ON blocker.id = dependency.blocker_id
    JOIN issue_status AS blocker_status ON blocker_status.id = blocker.status_id
    WHERE dependency.blocked_id = issue.id AND NOT blocker_status.completed
) AS blockers
CROSS JOIN LATERAL (
    SELECT CASE WHEN $16::boolean THEN priority.sort_order ELSE 0 END AS priority_order
) AS ordering
WHERE ($1::text IS NULL OR strpos(lower(issue.number), lower($1::text)) > 0
                        OR strpos(lower(issue.title), lower($1::text)) > 0)
  AND ($2::jsonb = '[]'::jsonb OR issue.status_id IN (
      SELECT value::integer FROM jsonb_array_elements_text($2::jsonb)
  ))
  AND ($3::jsonb = '[]'::jsonb OR issue.type_id IN (
      SELECT value::integer FROM jsonb_array_elements_text($3::jsonb)
  ))
  AND ($4::jsonb = '[]'::jsonb OR issue.priority_id IN (
      SELECT value::integer FROM jsonb_array_elements_text($4::jsonb)
  ))
  AND ($5::text IS NULL OR issue.app = $5::text)
  AND ($6::uuid IS NULL OR issue.assignee_id = $6::uuid)
  AND ($7::uuid IS NULL OR EXISTS (
      SELECT FROM issue_dependency WHERE blocker_id = issue.id AND blocked_id = $7::uuid
  ))
  AND ($8::uuid IS NULL OR EXISTS (
      SELECT FROM issue_dependency WHERE blocker_id = $8::uuid AND blocked_id = issue.id
  ))
  AND ($9::boolean IS NOT TRUE OR issue.assignee_id IS NULL)
  AND ($10::uuid IS NULL OR issue.parent_id = $10::uuid)
  AND ($11::boolean IS NOT TRUE OR issue.parent_id IS NULL)
  AND ($12::boolean IS NOT TRUE OR children.total = 0)
  AND ($13::boolean IS NOT TRUE OR (status.code = 'ready' AND children.total = 0 AND blockers.unsatisfied_count = 0))
  AND ($14::boolean IS NULL OR $14::boolean = (blockers.unsatisfied_count > 0))
  AND ($15::boolean IS TRUE OR NOT status.closed)
  AND ($17::text IS NULL OR (ordering.priority_order, rank.position, rank.id) > (
      SELECT priority_order, position, id FROM anchor
  ))
ORDER BY ordering.priority_order, rank.position, rank.id
LIMIT LEAST(GREATEST(COALESCE($18::integer, 50), 1), 100);
