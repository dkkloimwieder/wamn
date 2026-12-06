SELECT blocker.type_id AS "type_id!",
       blocker.status_id AS "status_id!",
       count(*) AS "count!"
FROM issue_dependency AS dependency
JOIN issue AS blocker ON blocker.id = dependency.blocker_id
WHERE dependency.blocked_id = $1::uuid
GROUP BY blocker.type_id, blocker.status_id
ORDER BY blocker.type_id, blocker.status_id;
