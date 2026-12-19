SELECT p.active AND e.active AS active, o.status_version AS version,
       d.org, d.project, d.env, d.instance_suffix
FROM registry.project_env d
JOIN registry.org o ON o.id = d.org
JOIN registry.project p ON p.org = d.org AND p.id = d.project
JOIN registry.env e ON e.org = d.org AND e.env = d.env
WHERE d.active
ORDER BY d.org, d.project, d.env;
