CREATE TABLE identity.project_access_loss (
    principal_id uuid NOT NULL,
    org text NOT NULL,
    project text NOT NULL,
    env text NOT NULL,
    version bigint NOT NULL CHECK (version > 0),
    PRIMARY KEY (principal_id, org, project, env)
);

-- Use the same org and environment restrictions as the membership rows.
ALTER TABLE identity.project_access_loss ENABLE ROW LEVEL SECURITY;
DO $$
DECLARE
    policy_sql text;
BEGIN
    SELECT format('CREATE POLICY login_org ON identity.project_access_loss USING (%s) WITH CHECK (%s)',
                  pg_get_expr(polqual, polrelid), pg_get_expr(polwithcheck, polrelid))
    INTO STRICT policy_sql FROM pg_policy
    WHERE polrelid = 'identity.project_env_membership'::regclass AND polname = 'login_org';
    EXECUTE policy_sql;
END
$$;

-- Authority triggers evaluate all environments, even for a login limited to one.
CREATE FUNCTION identity.user_project_admin(principal uuid, org_id text, project_id text)
RETURNS boolean LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT EXISTS (SELECT FROM identity.principal p
        JOIN identity.org_membership m ON m.principal_id=p.id AND m.org=org_id AND m.active
        WHERE p.id=principal AND p.type='user' AND p.active
        AND (EXISTS (SELECT FROM identity.org_role r WHERE r.principal_id=p.id AND r.org=org_id AND r.role='org-admin')
          OR EXISTS (SELECT FROM identity.project_role r WHERE r.principal_id=p.id AND r.org=org_id AND r.project=project_id AND r.role='project-admin')))
$$;
REVOKE ALL ON FUNCTION identity.user_project_admin(uuid,text,text) FROM PUBLIC;

CREATE FUNCTION identity.user_project_access(principal uuid, org_id text, env_name text, project_id text)
RETURNS boolean LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT EXISTS (SELECT FROM registry.project_env e WHERE e.org=org_id AND e.env=env_name AND e.project=project_id AND e.active)
    AND (identity.user_project_admin(principal,org_id,project_id)
      OR EXISTS (SELECT FROM identity.project_env_membership m
        JOIN identity.org_membership om USING (principal_id,org)
        JOIN identity.principal p ON p.id=m.principal_id
        WHERE m.principal_id=principal AND m.org=org_id AND m.env=env_name AND m.project=project_id
          AND om.active AND p.active AND p.type='user'))
$$;
REVOKE ALL ON FUNCTION identity.user_project_access(uuid,text,text,text) FROM PUBLIC;

CREATE OR REPLACE FUNCTION identity.project_admin_grant(principal uuid, org_id text, project_id text)
RETURNS boolean LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT (NOT ((COALESCE(pg_has_role(session_user, to_regrole('wamn_control'), 'member'), false)
                  OR COALESCE(pg_has_role(session_user, to_regrole('wamn_apply'), 'member'), false))
                 AND NOT EXISTS (SELECT FROM pg_roles WHERE rolname = session_user AND rolsuper))
            OR (org_id = registry.login_org()) IS TRUE)
    AND identity.user_project_admin(principal,org_id,project_id)
$$;

CREATE OR REPLACE FUNCTION identity.project_access_grant(principal uuid, org_id text, env_name text, project_id text)
RETURNS boolean LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT (NOT ((COALESCE(pg_has_role(session_user, to_regrole('wamn_control'), 'member'), false)
                  OR COALESCE(pg_has_role(session_user, to_regrole('wamn_apply'), 'member'), false))
                 AND NOT EXISTS (SELECT FROM pg_roles WHERE rolname = session_user AND rolsuper))
            OR org_id = registry.login_org())
    AND (NOT starts_with(session_user::text, 'wamn_apply_env_')
         OR (env_name = registry.login_env()) IS TRUE)
    AND identity.user_project_access(principal,org_id,env_name,project_id)
$$;

CREATE OR REPLACE FUNCTION identity.advance_project_authority(principal uuid, org_id text)
RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    next_version bigint;
BEGIN
    INSERT INTO identity.project_authority_version AS stored (principal_id, org, version)
    VALUES (principal, org_id, 1)
    ON CONFLICT (principal_id, org) DO UPDATE SET version = stored.version + 1
    RETURNING version INTO next_version;

    INSERT INTO identity.project_access_loss (principal_id, org, project, env, version)
    SELECT principal, e.org, e.project, e.env, next_version
    FROM registry.project_env e
    WHERE e.org = org_id AND NOT identity.user_project_access(principal,e.org,e.env,e.project)
    ON CONFLICT (principal_id, org, project, env) DO UPDATE SET version = EXCLUDED.version;
END
$$;

CREATE OR REPLACE FUNCTION identity.advance_principal_authority() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE
    locked record;
BEGIN
    FOR locked IN
        SELECT principal_id, org FROM identity.project_authority_version
        WHERE principal_id = NEW.id ORDER BY principal_id, org FOR NO KEY UPDATE
    LOOP
        PERFORM identity.advance_project_authority(locked.principal_id, locked.org);
    END LOOP;
    RETURN NULL;
END
$$;

CREATE OR REPLACE FUNCTION identity.advance_project_env_authority() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE
    locked record;
BEGIN
    FOR locked IN
        SELECT principal_id, org FROM identity.project_authority_version
        WHERE org = NEW.org ORDER BY principal_id FOR NO KEY UPDATE
    LOOP
        PERFORM identity.advance_project_authority(locked.principal_id, locked.org);
    END LOOP;
    RETURN NULL;
END
$$;
