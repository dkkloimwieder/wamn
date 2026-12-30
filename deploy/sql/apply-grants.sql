-- Grant apply access during finalization.
DO $apply_connect$ BEGIN
    EXECUTE format('GRANT CONNECT ON DATABASE %I TO wamn_apply', current_database());
END $apply_connect$;
GRANT USAGE ON SCHEMA registry, identity, catalog TO wamn_apply;
GRANT EXECUTE ON FUNCTION registry.recovery_base(text), registry.login_org(), registry.login_env(), registry.login_principal(uuid) TO wamn_apply;
GRANT SELECT ON registry.org, registry.project_env,
    registry.target, identity.org_role, identity.project_role,
    identity.project_env_membership, identity.principal TO wamn_apply;
GRANT SELECT ON registry.integration_type, registry.integration_type_version TO wamn_apply;
REVOKE SELECT (platform_domain) ON registry.meta FROM wamn_apply;
REVOKE INSERT (org, id) ON registry.project FROM wamn_apply;
GRANT SELECT (org, id, active) ON registry.project TO wamn_apply;
GRANT INSERT (org, env, project, instance_suffix) ON registry.project_env TO wamn_apply;
GRANT UPDATE (instance_suffix, active, schema_mode, applied) ON registry.project_env TO wamn_apply;
GRANT SELECT, INSERT, UPDATE ON registry.env_app TO wamn_apply;
GRANT SELECT, INSERT, UPDATE, DELETE ON registry.env_app_connection, registry.env_integration
    TO wamn_apply;
REVOKE INSERT (principal_id, org, project, env) ON identity.project_env_membership FROM wamn_apply;
-- The apply worker deletes memberships when it deactivates a project in an environment (env::registry::deployment).
GRANT DELETE ON identity.project_role, identity.project_env_membership TO wamn_apply;
GRANT SELECT, INSERT, DELETE ON registry.event_reader TO wamn_apply;
GRANT SELECT, INSERT, UPDATE (end_lsn, resync_at), DELETE ON registry.capture_gap TO wamn_apply;

-- wamn_apply uses UPDATE (active) on identity.org_membership only for row locks.
-- Callers use identity::org::lock_org_memberships and env::env_fill::lock_membership.
GRANT SELECT (principal_id, org, active), UPDATE (active)
    ON identity.org_membership TO wamn_apply;
GRANT SELECT ON identity.project_authority_version, identity.project_access_loss TO wamn_apply;

GRANT SELECT ON registry.env TO wamn_apply;
GRANT UPDATE (disposable, target_id, readiness_budget_seconds, drain_bound_seconds, revocation_seconds,
              applied_bundle_digest, applied_inputs_digest, host_pods, guest_pool_size)
    ON registry.env TO wamn_apply;

GRANT USAGE ON SCHEMA provisioning TO wamn_apply;
GRANT INSERT, SELECT (command_id, outcome) ON provisioning.platform_event TO wamn_apply;

GRANT EXECUTE ON FUNCTION identity.is_project_admin(uuid,text,text,text),
    identity.has_project_access(uuid,text,text,text),
    identity.project_admin_grant(uuid,text,text,text),
    identity.project_access_grant(uuid,text,text,text) TO wamn_apply;
