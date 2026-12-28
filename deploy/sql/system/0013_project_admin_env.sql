-- Log the old keys and their replacements without changing grant stamps
-- or recording temporary access losses during the conversion.
ALTER TABLE identity.project_role
    DISABLE TRIGGER wamn_record_history_stamp,
    DISABLE TRIGGER project_authority_version;
CREATE TEMP TABLE expanded_roles ON COMMIT DROP AS
    SELECT r.principal_id, r.org, e.env, r.project, r.role,
           r.created_at, r.created_by, r.updated_at, r.updated_by
    FROM identity.project_role r
    JOIN registry.project_env e USING (org, project) WHERE e.active;
DELETE FROM identity.project_role;
ALTER TABLE identity.project_role
    DROP CONSTRAINT project_role_pkey,
    DROP CONSTRAINT project_role_org_project_fkey,
    ADD COLUMN env text NOT NULL,
    ADD PRIMARY KEY (principal_id, org, env, project, role),
    ADD FOREIGN KEY (org, env, project) REFERENCES registry.project_env (org, env, project) ON DELETE RESTRICT;
INSERT INTO identity.project_role
    (principal_id, org, env, project, role, created_at, created_by, updated_at, updated_by)
SELECT principal_id, org, env, project, role, created_at, created_by, updated_at, updated_by
FROM expanded_roles;
ALTER TABLE identity.project_role
    ENABLE TRIGGER wamn_record_history_stamp,
    ENABLE TRIGGER project_authority_version;

CREATE TRIGGER project_role_require_active
    AFTER INSERT OR UPDATE OF org, env, project ON identity.project_role
    FOR EACH ROW EXECUTE FUNCTION identity.require_active_project_env();

DROP POLICY login_org ON identity.project_role;
DO $$
DECLARE
    policy_sql text;
BEGIN
    SELECT format('CREATE POLICY login_org ON identity.project_role USING (%s) WITH CHECK (%s)',
                  pg_get_expr(polqual, polrelid), pg_get_expr(polwithcheck, polrelid))
    INTO STRICT policy_sql FROM pg_policy
    WHERE polrelid = 'identity.project_env_membership'::regclass AND polname = 'login_org';
    EXECUTE policy_sql;
END
$$;

DROP FUNCTION identity.is_project_admin(uuid,text,text);
DROP FUNCTION identity.project_admin_grant(uuid,text,text);
DROP FUNCTION identity.user_project_admin(uuid,text,text);

CREATE FUNCTION identity.user_project_admin(principal uuid, org_id text, env_name text, project_id text)
RETURNS boolean LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT EXISTS (SELECT FROM identity.principal p
        JOIN identity.org_membership m ON m.principal_id=p.id AND m.org=org_id AND m.active
        WHERE p.id=principal AND p.type='user' AND p.active
        AND (EXISTS (SELECT FROM identity.org_role r WHERE r.principal_id=p.id AND r.org=org_id AND r.role='org-admin')
          OR EXISTS (SELECT FROM identity.project_role r WHERE r.principal_id=p.id AND r.org=org_id AND r.env=env_name AND r.project=project_id AND r.role='project-admin')))
$$;
REVOKE ALL ON FUNCTION identity.user_project_admin(uuid,text,text,text) FROM PUBLIC;

CREATE OR REPLACE FUNCTION identity.user_project_access(principal uuid, org_id text, env_name text, project_id text)
RETURNS boolean LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT EXISTS (SELECT FROM registry.project_env e WHERE e.org=org_id AND e.env=env_name AND e.project=project_id AND e.active)
    AND (identity.user_project_admin(principal,org_id,env_name,project_id)
      OR EXISTS (SELECT FROM identity.project_env_membership m
        JOIN identity.org_membership om USING (principal_id,org)
        JOIN identity.principal p ON p.id=m.principal_id
        WHERE m.principal_id=principal AND m.org=org_id AND m.env=env_name AND m.project=project_id
          AND om.active AND p.active AND p.type='user'))
$$;
REVOKE ALL ON FUNCTION identity.user_project_access(uuid,text,text,text) FROM PUBLIC;

CREATE FUNCTION identity.project_admin_grant(principal uuid, org_id text, env_name text, project_id text)
RETURNS boolean LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT (NOT ((COALESCE(pg_has_role(session_user, to_regrole('wamn_control'), 'member'), false)
                  OR COALESCE(pg_has_role(session_user, to_regrole('wamn_apply'), 'member'), false))
                 AND NOT EXISTS (SELECT FROM pg_roles WHERE rolname = session_user AND rolsuper))
            OR (org_id = registry.login_org()) IS TRUE)
    AND (NOT starts_with(session_user::text, 'wamn_apply_env_')
         OR (env_name = registry.login_env()) IS TRUE)
    AND identity.user_project_admin(principal,org_id,env_name,project_id)
$$;

REVOKE ALL ON FUNCTION identity.project_admin_grant(uuid,text,text,text) FROM PUBLIC;

CREATE FUNCTION identity.is_project_admin(principal uuid, org_id text, env_name text, project_id text)
RETURNS boolean LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT EXISTS (SELECT FROM registry.org o WHERE o.id=org_id AND o.active)
    AND NOT EXISTS (SELECT FROM registry.project p
                    WHERE p.org=org_id AND p.id=project_id AND NOT p.active)
    AND identity.project_admin_grant(principal,org_id,env_name,project_id)
$$;
REVOKE ALL ON FUNCTION identity.is_project_admin(uuid,text,text,text) FROM PUBLIC;
