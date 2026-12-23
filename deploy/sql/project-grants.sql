-- Run as the project database owner after the numbered migrations.
GRANT USAGE ON SCHEMA catalog TO wamn_app;

GRANT USAGE ON SCHEMA platform TO wamn_app;
GRANT SELECT ON platform.external_system, platform.connection, platform.connection_generation TO wamn_app;
REVOKE ALL ON platform.connection_app FROM wamn_app;
REVOKE ALL ON platform.credential, platform.credential_value,
    platform.oauth_token, platform.oauth_authorization FROM wamn_app;
REVOKE ALL ON platform.connection_event, platform.connection_event_type,
    platform.connection_event_outcome FROM wamn_app;

-- The app role can read the package and workflow catalog.
GRANT SELECT ON catalog.package,
    catalog.connection_requirement,
    catalog.workflow
TO wamn_app;

-- Provisioning installs the shared privilege roles before applying this schema.
GRANT USAGE ON SCHEMA platform TO wamn_app;

-- The platform writes the account and configuration tables. The app role reads
-- the account tables below to authorize requests.
GRANT SELECT ON platform."user" TO wamn_app;
GRANT SELECT ON platform.role TO wamn_app;
GRANT SELECT ON platform.user_role TO wamn_app;
GRANT SELECT ON platform.permission TO wamn_app;
GRANT SELECT ON platform.env TO wamn_app;

-- The app role claims, reads, finishes, completes and releases write log keys
-- only through these functions, and checks the caller of a write before its commit.
REVOKE ALL ON platform.write_log FROM wamn_app;
GRANT EXECUTE ON FUNCTION platform.claim_write_log(text, text, bytea),
    platform.read_write_log(text, text),
    platform.finish_write_log(text, text, text),
    platform.complete_write_log(text, text, text),
    platform.release_write_log(text, text),
    platform.require_caller()
TO wamn_app;

GRANT SELECT ON platform.external_system, platform.connection TO wamn_app;
-- The app role can read the configuration tables.
GRANT SELECT ON platform.file, platform.number_sequence, platform.number_counter TO wamn_app;

-- The app role writes counters and patterns through these functions.
GRANT EXECUTE ON FUNCTION platform.next_number(text, json), platform.peek_number(text, json) TO wamn_app;
GRANT EXECUTE ON FUNCTION platform.bump_counter(uuid, text, text) TO wamn_app;
GRANT EXECUTE ON FUNCTION platform.assign_counter(uuid, text, text) TO wamn_app;
GRANT EXECUTE ON FUNCTION platform.set_counter(uuid, text, text, bigint) TO wamn_app;
GRANT EXECUTE ON FUNCTION platform.set_pattern(uuid, text, jsonb, text[], text[]) TO wamn_app;
GRANT EXECUTE ON FUNCTION platform.number_counter_progress(name) TO wamn_app, pg_read_all_data;
GRANT EXECUTE ON FUNCTION platform.number_counter_patterns(uuid) TO wamn_app;

GRANT USAGE ON SCHEMA wamn_run TO wamn_app;
-- Application SQL reads run history.
REVOKE ALL PRIVILEGES ON TABLE wamn_run.run FROM wamn_app;
GRANT SELECT ON wamn_run.run TO wamn_app;
-- Only host roles can read or write the queue.
REVOKE ALL PRIVILEGES ON TABLE wamn_run.run_queue FROM wamn_app;
