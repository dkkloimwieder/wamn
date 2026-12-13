ALTER TABLE registry.org ADD COLUMN status_version bigint NOT NULL DEFAULT 0;

-- Serialize status changes within the org, including changes to different flags.
CREATE FUNCTION registry.advance_status() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE
    target_project text;
    target_env text;
BEGIN
    UPDATE registry.org SET status_version = status_version + 1 WHERE id = NEW.org;
    IF NEW.active THEN
        RETURN NULL;
    END IF;

    -- A later activation must not hide a revocation from identity maintenance.
    IF TG_TABLE_NAME = 'project' THEN
        target_project := NEW.id;
    ELSE
        target_env := NEW.env;
    END IF;
    WITH revoked AS (
        UPDATE identity.nats_user
        SET revoked_at = issued_at
        WHERE org = NEW.org AND revoked_at IS NULL
          AND (target_project IS NULL OR project = target_project)
          AND (target_env IS NULL OR env = target_env)
        RETURNING issuer, org, env
    )
    UPDATE identity.nats_key
    SET published = false,
        issued_at = GREATEST(issued_at + 1, floor(EXTRACT(EPOCH FROM clock_timestamp()))::bigint)
    WHERE key_type = 'env' AND (issuer, org, env) IN (SELECT issuer, org, env FROM revoked);
    RETURN NULL;
END
$$;
REVOKE ALL ON FUNCTION registry.advance_status() FROM PUBLIC;

CREATE TRIGGER advance_status AFTER UPDATE OF active ON registry.project
    FOR EACH ROW EXECUTE FUNCTION registry.advance_status();
CREATE TRIGGER advance_status AFTER UPDATE OF active ON registry.env
    FOR EACH ROW EXECUTE FUNCTION registry.advance_status();

-- Finish a concurrent registration before deactivation scans the users, or
-- refuse it if the flag changed while the insert waited.
CREATE FUNCTION identity.require_active_nats_status() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
BEGIN
    PERFORM FROM registry.env WHERE org = NEW.org AND env = NEW.env AND active FOR SHARE;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF NEW.project IS NOT NULL THEN
        PERFORM FROM registry.project WHERE org = NEW.org AND id = NEW.project AND active FOR SHARE;
        IF NOT FOUND THEN
            RETURN NULL;
        END IF;
    END IF;
    RETURN NEW;
END
$$;
REVOKE ALL ON FUNCTION identity.require_active_nats_status() FROM PUBLIC;
CREATE TRIGGER require_active_nats_status BEFORE INSERT ON identity.nats_user
    FOR EACH ROW EXECUTE FUNCTION identity.require_active_nats_status();

-- Earlier deactivations can still be waiting for identity maintenance.
-- Stage them before reactivation can hide the inactive flags.
WITH revoked AS (
    UPDATE identity.nats_user u SET revoked_at = u.issued_at
    FROM registry.env e
    WHERE (u.org, u.env) = (e.org, e.env) AND u.revoked_at IS NULL
      AND (NOT e.active OR EXISTS (
          SELECT FROM registry.project p
          WHERE (p.org, p.id) = (u.org, u.project) AND NOT p.active
      ))
    RETURNING u.issuer, u.org, u.env
)
UPDATE identity.nats_key
SET published = false,
    issued_at = GREATEST(issued_at + 1, floor(EXTRACT(EPOCH FROM clock_timestamp()))::bigint)
WHERE key_type = 'env' AND (issuer, org, env) IN (SELECT issuer, org, env FROM revoked);
