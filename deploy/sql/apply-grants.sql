-- Apply reads and writes system declarations through this exact surface.
DO $apply_connect$ BEGIN
    EXECUTE format('GRANT CONNECT ON DATABASE %I TO wamn_apply', current_database());
END $apply_connect$;
GRANT USAGE ON SCHEMA registry, identity, catalog TO wamn_apply;
GRANT EXECUTE ON FUNCTION registry.login_org(), registry.login_env(), registry.login_principal(uuid) TO wamn_apply;
GRANT SELECT ON registry.org, registry.project_env,
    registry.target, identity.org_role, identity.project_role,
    identity.project_env_membership, identity.principal TO wamn_apply;
GRANT SELECT ON registry.integration_type, registry.integration_type_version TO wamn_apply;
GRANT SELECT (platform_domain) ON registry.meta TO wamn_apply;
GRANT SELECT (org, id, active), INSERT (org, id) ON registry.project TO wamn_apply;
GRANT INSERT (org, env, project, secret_name, secret_namespace, instance_suffix) ON registry.project_env TO wamn_apply;
GRANT UPDATE (secret_name, secret_namespace, instance_suffix, active, schema_mode, applied)
    ON registry.project_env TO wamn_apply;
GRANT SELECT, INSERT, UPDATE ON registry.env_app TO wamn_apply;
GRANT SELECT, INSERT, UPDATE, DELETE ON registry.env_app_connection, registry.env_integration
    TO wamn_apply;
GRANT INSERT (principal_id, org, project, env) ON identity.project_env_membership TO wamn_apply;
GRANT DELETE ON identity.project_env_membership TO wamn_apply;
GRANT SELECT, INSERT, DELETE ON registry.event_reader TO wamn_apply;
GRANT SELECT, INSERT, UPDATE (end_lsn, resync_at), DELETE ON registry.capture_gap TO wamn_apply;

-- The grant projection locks the org membership row.
GRANT SELECT (principal_id, org, active), UPDATE (active)
    ON identity.org_membership TO wamn_apply;
GRANT SELECT ON identity.project_authority_version TO wamn_apply;

GRANT SELECT ON registry.env TO wamn_apply;
GRANT UPDATE (disposable, target_id, readiness_budget_seconds, drain_bound_seconds, revocation_seconds)
    ON registry.env TO wamn_apply;

GRANT USAGE ON SCHEMA provisioning TO wamn_apply;
GRANT INSERT, SELECT (command_id, outcome) ON provisioning.platform_event TO wamn_apply;

GRANT EXECUTE ON FUNCTION identity.is_project_admin(uuid,text,text), identity.has_project_access(uuid,text,text,text) TO wamn_apply;
GRANT EXECUTE ON FUNCTION identity.project_admin_grant(uuid,text,text),
    identity.project_access_grant(uuid,text,text,text) TO wamn_apply;

-- This file also runs when the system schema already exists.
ALTER FUNCTION wamn_history.log_row_change() SECURITY DEFINER;
REVOKE USAGE ON SCHEMA wamn_history FROM wamn_apply, wamn_control;
REVOKE EXECUTE ON FUNCTION wamn_history.row_image(record) FROM wamn_apply, wamn_control;

DO $revoke_history_insert$
DECLARE history record;
BEGIN
    FOR history IN
        SELECT n.nspname, c.relname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relkind IN ('r', 'p') AND c.relname::text ~ '_history$'
    LOOP
        EXECUTE format('REVOKE INSERT ON %I.%I FROM wamn_apply, wamn_control',
                       history.nspname, history.relname);
    END LOOP;
END
$revoke_history_insert$;
