-- Grant org control access during control store installation.
DO $control_connect$ BEGIN
    EXECUTE format('GRANT CONNECT ON DATABASE %I TO wamn_control', current_database());
END $control_connect$;

REVOKE ALL PRIVILEGES ON ALL TABLES IN SCHEMA identity, provisioning, registry FROM wamn_control;
REVOKE ALL PRIVILEGES ON SCHEMA identity, provisioning, registry FROM wamn_control;
GRANT USAGE ON SCHEMA identity, provisioning, registry TO wamn_control;
GRANT SELECT, INSERT, UPDATE, DELETE ON identity.org_membership, identity.org_role,
    identity.project_env_membership, identity.project_role TO wamn_control;
GRANT SELECT ON identity.password_login, identity.project_authority_version,
    identity.project_access_loss TO wamn_control;
REVOKE INSERT, UPDATE ON identity.principal FROM wamn_control;
GRANT SELECT ON identity.principal TO wamn_control;
GRANT INSERT, SELECT (command_id, outcome) ON provisioning.platform_event TO wamn_control;
GRANT SELECT (platform_domain) ON registry.meta TO wamn_control;
GRANT SELECT (id, active, status_version) ON registry.org TO wamn_control;
GRANT SELECT ON registry.integration_type, registry.integration_type_version,
    registry.integration_type_auth, registry.auth_type, registry.project_env, registry.env_app,
    registry.env_app_connection, registry.env_integration, registry.target, registry.env TO wamn_control;
-- Control's project.create is the only creator of project rows (crates/env/src/env_org.rs::create_project).
GRANT SELECT, INSERT ON registry.project TO wamn_control;
GRANT UPDATE (active) ON registry.env, registry.project TO wamn_control;

GRANT EXECUTE ON FUNCTION registry.configure_integration_type(text,text,jsonb),
    registry.control_login(text), registry.recovery_base(text), registry.login_org(), registry.login_env(),
    registry.login_principal(uuid), identity.principal_in_login_org_only(uuid),
    identity.is_project_admin(uuid,text,text,text), identity.has_project_access(uuid,text,text,text),
    identity.project_admin_grant(uuid,text,text,text), identity.project_access_grant(uuid,text,text,text)
    TO wamn_control;
