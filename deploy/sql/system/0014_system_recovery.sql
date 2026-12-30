ALTER TABLE registry.meta ADD COLUMN recovery_archive text;

-- The low 32 bits count changes since recovery.
CREATE FUNCTION registry.recovery_base(org_id text) RETURNS bigint
LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT COALESCE((SELECT (status_version >> 32) << 32 FROM registry.org WHERE id = org_id), 0)
$$;
REVOKE ALL ON FUNCTION registry.recovery_base(text) FROM PUBLIC;

CREATE OR REPLACE FUNCTION identity.advance_project_authority(principal uuid, org_id text)
RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    next_version bigint;
BEGIN
    INSERT INTO identity.project_authority_version AS stored (principal_id, org, version)
    VALUES (principal, org_id, registry.recovery_base(org_id) + 1)
    ON CONFLICT (principal_id, org) DO UPDATE SET version = stored.version + 1
    RETURNING version INTO next_version;

    INSERT INTO identity.project_access_loss (principal_id, org, project, env, version)
    SELECT principal, e.org, e.project, e.env, next_version
    FROM registry.project_env e
    WHERE e.org = org_id AND NOT identity.user_project_access(principal,e.org,e.env,e.project)
    ON CONFLICT (principal_id, org, project, env) DO UPDATE SET version = EXCLUDED.version;
END
$$;
REVOKE ALL ON FUNCTION identity.advance_project_authority(uuid,text) FROM PUBLIC;

INSERT INTO registry.platform_event_type (code, label) VALUES
    ('project_env_restore', 'Restore project in env');
