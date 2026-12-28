-- Permit host authentication and integration type reads.
DO $connect$ BEGIN
    EXECUTE format('GRANT CONNECT ON DATABASE %I TO wamn_system_reader', current_database());
END $connect$;

GRANT USAGE ON SCHEMA identity, registry TO wamn_system_reader;
GRANT EXECUTE ON FUNCTION registry.login_org(), registry.login_env(),
    registry.login_principal(uuid) TO wamn_system_reader;
GRANT EXECUTE ON FUNCTION identity.is_project_admin(uuid,text,text,text),
    identity.has_project_access(uuid,text,text,text) TO wamn_system_reader;
GRANT SELECT ON registry.integration_type, registry.integration_type_version, registry.auth_type,
    registry.project_env, registry.target TO wamn_system_reader;
GRANT SELECT ON identity.principal, identity.project_env_membership, identity.project_role,
    identity.password_login TO wamn_system_reader;
GRANT SELECT (principal_id, org, active) ON identity.org_membership TO wamn_system_reader;
