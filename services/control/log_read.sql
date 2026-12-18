SET autoload_known_extensions = false;
SET autoinstall_known_extensions = false;
SET allow_community_extensions = false;
SET allowed_directories = ['.'];
-- DuckDB disables changes to this path along with external access.
SET temp_directory = './spill';
SET enable_external_access = false;
SET errors_as_json = true;

SET VARIABLE p = (
    SELECT params FROM read_json('./params.json', auto_detect=false, columns={
        'org':'VARCHAR', 'env':'VARCHAR', 'project':'VARCHAR', 'app':'VARCHAR',
        'start':'TIMESTAMPTZ', 'end':'TIMESTAMPTZ', 'now':'TIMESTAMPTZ',
        'severities':'VARCHAR[]', 'retention':'MAP(VARCHAR, INTEGER)',
        'connection_id':'VARCHAR', 'run':'VARCHAR', 'trace_id':'VARCHAR',
        'row_limit':'UINTEGER', 'memory':'VARCHAR', 'threads':'UINTEGER', 'spill':'VARCHAR'
    }) AS params
);
SET memory_limit = getvariable('p').memory;
SET threads = getvariable('p').threads;
SET max_temp_directory_size = getvariable('p').spill;
SET lock_configuration = true;

WITH events AS (
    SELECT *, time::TIMESTAMPTZ AS event_time
    FROM read_json('data/*.jsonl.gz', format='newline_delimited', compression='gzip',
        auto_detect=false, ignore_errors=false, maximum_object_size=20971520,
        columns={
            'bytes':'INTEGER', 'schema_version':'INTEGER', 'truncated':'VARCHAR[]',
            'cluster':'VARCHAR', 'namespace':'VARCHAR', 'pod':'VARCHAR', 'container':'VARCHAR',
            'event_id':'VARCHAR', 'time':'VARCHAR', 'service':'VARCHAR', 'severity':'VARCHAR',
            'message':'VARCHAR', 'origin':'VARCHAR', 'audience':'VARCHAR', 'org':'VARCHAR',
            'env':'VARCHAR', 'project':'VARCHAR', 'app':'VARCHAR', 'component':'VARCHAR',
            'workload':'VARCHAR', 'package':'VARCHAR', 'digest':'VARCHAR', 'operation':'VARCHAR',
            'run':'VARCHAR', 'trace_id':'VARCHAR', 'span_id':'VARCHAR', 'connection_id':'VARCHAR',
            'request_body':'VARCHAR', 'response_body':'VARCHAR', 'fields_json':'VARCHAR'
        })
)
SELECT * EXCLUDE (event_time)
FROM events
WHERE CASE
    WHEN time IS NULL OR severity IS NULL OR audience IS NULL THEN error('Invalid log event')
    WHEN audience = 'application' THEN
      org = getvariable('p').org AND env = getvariable('p').env
      AND project = getvariable('p').project AND app = getvariable('p').app
      AND event_time >= getvariable('p').start AND event_time < getvariable('p').end
      AND list_contains(getvariable('p').severities, severity)
      AND event_time >= getvariable('p').now - to_days(getvariable('p').retention[severity])
      AND (getvariable('p').connection_id IS NULL OR connection_id = getvariable('p').connection_id)
      AND (getvariable('p').run IS NULL OR run = getvariable('p').run)
      AND (getvariable('p').trace_id IS NULL OR trace_id = getvariable('p').trace_id)
    ELSE false
  END
QUALIFY event_id IS NULL OR row_number() OVER (PARTITION BY event_id ORDER BY event_time DESC) = 1
ORDER BY event_time DESC
LIMIT (getvariable('p').row_limit);
