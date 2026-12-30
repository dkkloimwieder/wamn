//! Statements for system database bootstrap.

/// Record the installation's platform domain if it changed.
pub const UPDATE_PLATFORM_META_SQL: &str = "UPDATE registry.meta SET platform_domain = $1 \
     WHERE platform_domain IS DISTINCT FROM $1";

pub(crate) const RECOVER_SYSTEM_SQL: &str = "
    UPDATE identity.password_login SET revoked_at = clock_timestamp() WHERE revoked_at IS NULL;
    UPDATE identity.password_token SET consumed_at = clock_timestamp() WHERE consumed_at IS NULL;
    UPDATE identity.project_authority_version
    SET version = registry.recovery_base(org) + (version & 4294967295);
    INSERT INTO identity.project_access_loss (principal_id, org, project, env, version)
    SELECT v.principal_id, e.org, e.project, e.env, v.version
    FROM identity.project_authority_version v JOIN registry.project_env e USING (org)
    WHERE NOT identity.user_project_access(v.principal_id, e.org, e.env, e.project)
    ON CONFLICT (principal_id, org, project, env) DO UPDATE SET version = EXCLUDED.version;";

// Keep the low 32 bits. A second restore can start from the same old backup.
pub(crate) const RECOVER_STATUS_SQL: &str = "
    UPDATE registry.org SET status_version =
        (greatest((status_version >> 32) + 1, $1::bigint) << 32) + (status_version & 4294967295)";
