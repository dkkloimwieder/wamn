-- Permit host authentication and integration type reads.
DO $connect$ BEGIN
    EXECUTE format('GRANT CONNECT ON DATABASE %I TO wamn_system_reader', current_database());
END $connect$;

GRANT USAGE ON SCHEMA identity, registry, platform, wamn_authority TO wamn_system_reader;
GRANT INSERT ON platform.tx_identity TO wamn_system_reader;
GRANT EXECUTE ON FUNCTION wamn_authority.current_identity(), wamn_authority.current_principal_id(),
    wamn_authority.current_role(), wamn_authority.current_app(), identity.is_project_admin(uuid,text,text),
    identity.has_project_access(uuid,text,text,text) TO wamn_system_reader;
GRANT SELECT ON registry.integration_type, registry.integration_type_version, registry.auth_type,
    registry.project_env, registry.target TO wamn_system_reader;
GRANT SELECT ON identity.principal, identity.project_env_membership, identity.project_role,
    identity.password_login TO wamn_system_reader;
GRANT SELECT (principal_id, org, active) ON identity.org_membership TO wamn_system_reader;
