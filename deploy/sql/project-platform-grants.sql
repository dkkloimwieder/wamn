-- Project privileges for the platform login. The history setup grants transaction
-- identity access and grants access to each history table when it creates it.
GRANT USAGE ON SCHEMA catalog, wamn_run, wamn_history TO wamn_platform;

GRANT SELECT, INSERT, UPDATE ON platform."user", platform.pat, platform.role,
    platform.env, platform.user_authority_version TO wamn_platform;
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

-- Environment apply repeats these grants on existing projects.
-- Keep the app grants while an installed log function runs as the writer.
ALTER FUNCTION wamn_history.log_row_change() SECURITY DEFINER;
DO $revoke_history_insert$
DECLARE history record;
BEGIN
    FOR history IN
        SELECT n.oid AS schema_oid, n.nspname, c.relname,
               string_agg(quote_ident(a.attname), ', ') AS columns,
               CASE WHEN bool_or(a.attname = 'position' AND a.attidentity <> '') THEN
                   pg_get_serial_sequence(format('%I.%I', n.nspname, c.relname), 'position')
               END AS position_sequence
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
        WHERE c.relkind IN ('r', 'p') AND c.relname::text ~ '_history$'
        GROUP BY n.oid, n.nspname, c.relname
    LOOP
        EXECUTE format('REVOKE INSERT, INSERT (%s) ON %I.%I FROM wamn_platform',
                       history.columns, history.nspname, history.relname);
        IF NOT EXISTS (
            SELECT FROM pg_class source
            JOIN pg_trigger t ON t.tgrelid = source.oid
            JOIN pg_proc p ON p.oid = t.tgfoid
            WHERE source.relnamespace = history.schema_oid
              AND source.relname::text || '_history' = history.relname::text
              AND t.tgname = 'wamn_record_history_log' AND NOT p.prosecdef
        ) THEN
            EXECUTE format('REVOKE INSERT, UPDATE, DELETE ON %I.%I FROM wamn_app',
                           history.nspname, history.relname);
            IF history.position_sequence IS NOT NULL THEN
                EXECUTE format('REVOKE ALL ON SEQUENCE %s FROM wamn_app', history.position_sequence);
            END IF;
        END IF;
    END LOOP;
END
$revoke_history_insert$;

GRANT SELECT, INSERT, UPDATE ON wamn_run.run TO wamn_platform;
GRANT SELECT, INSERT, UPDATE, DELETE ON wamn_run.run_queue TO wamn_platform;

GRANT SELECT, DELETE ON platform.write_log TO wamn_platform;
GRANT SELECT, INSERT, UPDATE ON wamn_history.pruning_watermark TO wamn_platform;
GRANT EXECUTE ON FUNCTION platform.prune_tx_identity() TO wamn_platform;
REVOKE EXECUTE ON FUNCTION wamn_history.row_image(record),
    wamn_history.timestamptz_image(timestamptz) FROM wamn_platform;
