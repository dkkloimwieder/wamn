-- Grant authorization checks during control store installation if the role exists.
DO $apply_authority$ BEGIN
    IF to_regrole('wamn_apply') IS NOT NULL THEN
        GRANT EXECUTE ON FUNCTION identity.is_project_admin(uuid,text,text),
            identity.has_project_access(uuid,text,text,text) TO wamn_apply;
    END IF;
END $apply_authority$;
