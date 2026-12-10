-- The host claims, reads, finishes, completes and releases write log keys
-- through these functions. The app role holds no right on platform.write_log itself.
-- Each function that changes or reads the table does so with one statement, so
-- its waits, conflicts and errors are those of that statement.
-- The host also checks the caller of a write before its commit here.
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
-- A claim that commits before its result, such as a two-step claim, completes
-- through this function.
CREATE FUNCTION platform.complete_write_log(target_operation text, target_key text,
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
REVOKE ALL ON FUNCTION platform.complete_write_log(text, text, text) FROM PUBLIC;

-- Refuse with SQLSTATE WAMN3 when the transaction has no caller.
-- The begin batch always sets wamn.principal_id, and the setting ends with the
-- transaction. With no caller, application SQL has ended the host transaction.
-- The commit batch of every write calls this function before COMMIT, directly
-- or through platform.finish_write_log.
CREATE FUNCTION platform.require_caller()
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF NULLIF(current_setting('wamn.principal_id', true), '') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = 'WAMN3', MESSAGE = 'caller-required';
    END IF;
END
$$;
REVOKE ALL ON FUNCTION platform.require_caller() FROM PUBLIC;

-- Complete the claim in the transaction that holds it, before its commit.
-- With no caller, the function refuses through platform.require_caller, and
-- the claim stays open.
CREATE FUNCTION platform.finish_write_log(target_operation text, target_key text,
                                          target_result text)
RETURNS SETOF text
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM platform.require_caller();
    RETURN QUERY SELECT platform.complete_write_log(target_operation, target_key, target_result);
END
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
