-- Grant access after the identity issuer role and control store exist.
DO $connect$ BEGIN
    EXECUTE format('GRANT CONNECT ON DATABASE %I TO wamn_identity_issuer', current_database());
END $connect$;

GRANT USAGE ON SCHEMA identity, registry TO wamn_identity_issuer;
REVOKE USAGE ON SCHEMA wamn_history FROM wamn_identity_issuer;
REVOKE EXECUTE ON FUNCTION wamn_history.row_image(record) FROM wamn_identity_issuer;

DO $revoke_history_insert$
DECLARE history record;
BEGIN
    FOR history IN
        SELECT n.nspname, c.relname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE c.relkind IN ('r', 'p') AND c.relname::text ~ '_history$'
    LOOP
        EXECUTE format('REVOKE INSERT ON %I.%I FROM wamn_identity_issuer',
                       history.nspname, history.relname);
    END LOOP;
END
$revoke_history_insert$;

GRANT SELECT, INSERT, UPDATE, DELETE ON identity.session_key, identity.session_signing_state TO wamn_identity_issuer;
GRANT SELECT, INSERT ON identity.nats_key TO wamn_identity_issuer;
GRANT UPDATE (project_count, issued_at, claim_limits, reserved_disk_bytes, published)
    ON identity.nats_key TO wamn_identity_issuer;
GRANT EXECUTE ON FUNCTION identity.is_project_admin(uuid,text,text),
    identity.has_project_access(uuid,text,text,text) TO wamn_identity_issuer;

GRANT SELECT (id, type, subject, display_name, active, email) ON identity.principal TO wamn_identity_issuer;
GRANT SELECT (principal_id, org, project, env) ON identity.project_env_membership TO wamn_identity_issuer;
GRANT SELECT (org, env, project, instance_suffix, active) ON registry.project_env TO wamn_identity_issuer;
GRANT SELECT (principal_id, org, project, role) ON identity.project_role TO wamn_identity_issuer;
GRANT SELECT (id, active) ON registry.org TO wamn_identity_issuer;
GRANT SELECT (org, id, active) ON registry.project TO wamn_identity_issuer;
GRANT SELECT (org, env, namespace, active, nats_connections, nats_consumers, nats_subscriptions,
    nats_payload_bytes, nats_streams_per_project, nats_disk_bytes_per_project)
    ON registry.env TO wamn_identity_issuer;
GRANT SELECT (principal_id, org, role) ON identity.org_role TO wamn_identity_issuer;
GRANT SELECT (principal_id, org, active) ON identity.org_membership TO wamn_identity_issuer;

GRANT INSERT (type, subject, email, display_name), UPDATE (active) ON identity.principal TO wamn_identity_issuer;
GRANT SELECT (principal_id, password_hash), INSERT (principal_id, password_hash), UPDATE (password_hash)
    ON identity.password_credential TO wamn_identity_issuer;
GRANT SELECT (token_hash, principal_id, purpose, expires_at, consumed_at),
    INSERT (token_hash, principal_id, purpose, expires_at), UPDATE (consumed_at)
    ON identity.password_token TO wamn_identity_issuer;
GRANT SELECT (id, principal_id, issuer, audience, authenticated_at, expires_at, renewal_expires_at, revoked_at),
    INSERT (principal_id, issuer, audience, authenticated_at, expires_at, renewal_expires_at),
    UPDATE (renewal_expires_at, revoked_at), DELETE ON identity.password_login TO wamn_identity_issuer;
GRANT SELECT (token_hash, login_id, consumed_at), INSERT (token_hash, login_id), UPDATE (consumed_at)
    ON identity.renewal_credential TO wamn_identity_issuer;
GRANT SELECT, INSERT, UPDATE, DELETE ON identity.password_attempt TO wamn_identity_issuer;
GRANT EXECUTE ON FUNCTION identity.lock_password_principal(uuid) TO wamn_identity_issuer;

GRANT EXECUTE ON FUNCTION registry.login_org(), registry.login_env(), registry.login_principal(uuid)
    TO wamn_identity_issuer;
