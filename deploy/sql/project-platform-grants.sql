-- Project privileges for the platform login. The history setup grants transaction
-- identity access and grants access to each history table when it creates it.
GRANT USAGE ON SCHEMA catalog, wamn_run, wamn_history TO wamn_platform;

GRANT SELECT, INSERT, UPDATE ON platform."user", platform.pat, platform.role,
    platform.env TO wamn_platform;
GRANT SELECT, INSERT, DELETE ON platform.user_role, platform.permission TO wamn_platform;

GRANT SELECT, INSERT, UPDATE ON platform.connection TO wamn_platform;
GRANT SELECT, INSERT ON platform.credential, platform.connection_generation,
    platform.connection_event TO wamn_platform;
GRANT SELECT, INSERT, DELETE ON platform.credential_value TO wamn_platform;
GRANT SELECT ON platform.connection_event_type, platform.connection_event_outcome TO wamn_platform;
-- The connection administrator locks the external system row before using it.
GRANT SELECT, INSERT, UPDATE, DELETE ON platform.external_system,
    platform.oauth_authorization, platform.oauth_token, platform.file TO wamn_platform;

GRANT SELECT, INSERT, UPDATE ON catalog.workflow TO wamn_platform;

-- History triggers insert these columns with the caller's privileges.
GRANT INSERT (row_key, type, operation, changed_by, changed_at, transaction_id, before, after)
    ON platform.user_history, platform.pat_history, platform.role_history,
       platform.env_history, platform.user_role_history, platform.permission_history,
       platform.connection_history, platform.credential_history,
       platform.connection_generation_history, platform.external_system_history,
       platform.file_history, catalog.workflow_history TO wamn_platform;

GRANT SELECT, INSERT, UPDATE ON wamn_run.run TO wamn_platform;
GRANT SELECT, INSERT, UPDATE, DELETE ON wamn_run.run_queue TO wamn_platform;

GRANT SELECT, DELETE ON platform.write_log TO wamn_platform;
GRANT SELECT, INSERT, UPDATE ON wamn_history.pruning_watermark TO wamn_platform;
GRANT EXECUTE ON FUNCTION platform.prune_tx_identity(),
    wamn_history.row_image(record), wamn_history.timestamptz_image(timestamptz) TO wamn_platform;
