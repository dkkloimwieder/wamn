-- The host claims, reads, finishes and releases write log keys through these
-- functions. The app role holds no right on platform.write_log itself.
-- Each function runs one statement, so its waits, conflicts and errors are
-- those of the statement alone.
-- ---------------------------------------------------------------------------

-- Insert the claim of one key, and return the key. A committed row of the key
-- returns no row. An uncommitted row of another transaction makes the insert
-- wait until that transaction ends: a commit returns no row, and a rollback
-- lets the insert claim the key.
CREATE FUNCTION platform.claim_write_log(target_operation text, target_key text,
                                         target_request bytea)
RETURNS SETOF text
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    INSERT INTO platform.write_log (operation, idempotency_key, request)
    VALUES (target_operation, target_key, target_request)
    ON CONFLICT (operation, idempotency_key) DO NOTHING
    RETURNING idempotency_key
$$;
REVOKE ALL ON FUNCTION platform.claim_write_log(text, text, bytea) FROM PUBLIC;

-- Return the request, the result and the age in seconds of the committed
-- claim of one key.
CREATE FUNCTION platform.read_write_log(target_operation text, target_key text)
RETURNS TABLE (request bytea, result text, age_seconds float8)
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT entry.request, entry.result,
           EXTRACT(EPOCH FROM (clock_timestamp() - entry.created_at))::float8
      FROM platform.write_log AS entry
     WHERE entry.operation = target_operation AND entry.idempotency_key = target_key
$$;
REVOKE ALL ON FUNCTION platform.read_write_log(text, text) FROM PUBLIC;

-- Store the result in the claim of one key that has none, and return the key.
CREATE FUNCTION platform.finish_write_log(target_operation text, target_key text,
                                          target_result text)
RETURNS SETOF text
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE platform.write_log AS entry SET result = target_result
     WHERE entry.operation = target_operation AND entry.idempotency_key = target_key
       AND entry.result IS NULL
    RETURNING entry.idempotency_key
$$;
REVOKE ALL ON FUNCTION platform.finish_write_log(text, text, text) FROM PUBLIC;

-- Delete the claim of one key that has no result, and return the key.
CREATE FUNCTION platform.release_write_log(target_operation text, target_key text)
RETURNS SETOF text
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    DELETE FROM platform.write_log AS entry
     WHERE entry.operation = target_operation AND entry.idempotency_key = target_key
       AND entry.result IS NULL
    RETURNING entry.idempotency_key
$$;
REVOKE ALL ON FUNCTION platform.release_write_log(text, text) FROM PUBLIC;
