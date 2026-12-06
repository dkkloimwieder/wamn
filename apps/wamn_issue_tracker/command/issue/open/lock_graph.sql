SELECT 1 AS "locked!"
FROM pg_advisory_xact_lock(hashtextextended('wamn_issue_tracker', 0));
