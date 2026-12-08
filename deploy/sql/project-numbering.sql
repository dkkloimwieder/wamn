-- Install once in the project setup transaction as the database owner.
-- Drain transactions that read the old pattern or wrote a counter.
LOCK TABLE platform.number_sequence IN ACCESS EXCLUSIVE MODE;
ALTER TABLE platform.number_counter RENAME TO number_counter_state;
REVOKE ALL ON platform.number_counter_state FROM PUBLIC, wamn_app;

ALTER TABLE platform.number_counter_state
    ADD COLUMN sequence_object name UNIQUE,
    -- A stale allocator plan cannot advance a migrated row.
    ADD CONSTRAINT number_counter_sequence_storage CHECK (
        sequence_object IS NULL OR (key_value = '' AND value = 1)
    );

-- Retain the previous issued number in a companion sequence on restart.
-- Its state follows the same visibility rules as the allocation sequence.
CREATE FUNCTION platform.save_number_counter_progress(object_name name, issued bigint)
RETURNS void
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
DECLARE
    previous_name name := object_name || '_previous';
    previous_sequence regclass := to_regclass(format('platform.%I', previous_name));
BEGIN
    IF previous_sequence IS NULL THEN
        IF issued IS NULL THEN
            RETURN;
        END IF;
        EXECUTE format('CREATE SEQUENCE platform.%I CACHE 1', previous_name);
        EXECUTE format('REVOKE ALL ON SEQUENCE platform.%I FROM PUBLIC, wamn_app', previous_name);
        previous_sequence := format('platform.%I', previous_name)::regclass;
    ELSE
        EXECUTE format('ALTER SEQUENCE platform.%I RESTART', previous_name);
    END IF;
    PERFORM setval(previous_sequence, coalesce(issued, 1), issued IS NOT NULL);
END;
$$;
REVOKE ALL ON FUNCTION platform.save_number_counter_progress(name, bigint) FROM PUBLIC;

CREATE FUNCTION platform.reset_number_counters()
RETURNS void
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
DECLARE
    object_name name;
    previous_name name;
BEGIN
    -- Drain guests that read counter state before restarting any sequence.
    LOCK TABLE platform.number_counter_state IN ACCESS EXCLUSIVE MODE;
    DELETE FROM platform.number_counter_state WHERE sequence_object IS NULL;
    FOR object_name IN
        SELECT sequence_object FROM platform.number_counter_state
        WHERE sequence_object IS NOT NULL
    LOOP
        EXECUTE format('ALTER SEQUENCE platform.%I RESTART', object_name);
        previous_name := object_name || '_previous';
        IF to_regclass(format('platform.%I', previous_name)) IS NOT NULL THEN
            EXECUTE format('ALTER SEQUENCE platform.%I RESTART', previous_name);
        END IF;
    END LOOP;
END;
$$;
REVOKE ALL ON FUNCTION platform.reset_number_counters() FROM PUBLIC;

CREATE FUNCTION platform.number_counter_progress(
    object_name name, OUT last_issued bigint, OUT next_value bigint
)
LANGUAGE plpgsql VOLATILE STRICT SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    allocation regclass;
    previous_sequence regclass;
    current_value bigint;
    called boolean;
BEGIN
    IF object_name::text !~ '^number_counter_[0-9a-f]{32}$' THEN
        RETURN;
    END IF;
    allocation := to_regclass(format('platform.%I', object_name));
    -- This takes the same relation lock as nextval. It permits allocations
    -- and keeps a restart from committing between the two progress reads.
    PERFORM pg_sequence_last_value(allocation);
    SELECT data.last_value, data.is_called INTO current_value, called
      FROM pg_get_sequence_data(allocation) AS data;
    IF called THEN
        last_issued := current_value;
        next_value := least(current_value, 9223372036854775806) + 1;
    ELSE
        previous_sequence := to_regclass(format('platform.%I', object_name || '_previous'));
        last_issued := pg_sequence_last_value(previous_sequence);
        next_value := current_value;
    END IF;
END;
$$;
REVOKE ALL ON FUNCTION platform.number_counter_progress(name) FROM PUBLIC;

-- Old guests read value - 1. Observers use next_value to restore a position.
CREATE VIEW platform.number_counter AS
SELECT c.sequence_id, c.counter, c.key_value,
       CASE WHEN c.sequence_object IS NULL THEN c.value
            WHEN progress.last_issued IS NULL THEN 1
            ELSE least(progress.last_issued, 9223372036854775806) + 1
       END AS value,
       c.created_at, c.created_by, c.updated_at, c.updated_by,
       progress.last_issued,
       coalesce(progress.next_value, c.value) AS next_value
FROM platform.number_counter_state AS c
LEFT JOIN LATERAL platform.number_counter_progress(c.sequence_object) AS progress ON true;

-- Only the owner and the authorized pattern setter call this function. Both
-- supply counter names from wamn-number-pattern and serialize pattern writes.
CREATE FUNCTION platform.ensure_number_counter_sequences(
    target_sequence uuid, counters text[], move_existing boolean DEFAULT false
)
RETURNS void
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
DECLARE
    counter_name text;
    initial bigint;
    object_name name;
BEGIN
    FOREACH counter_name IN ARRAY counters LOOP
        SELECT c.value, c.sequence_object INTO initial, object_name
          FROM platform.number_counter_state AS c
         WHERE c.sequence_id = target_sequence AND c.counter = counter_name AND c.key_value = '';
        IF object_name IS NOT NULL THEN
            CONTINUE;
        END IF;
        initial := coalesce(initial, 1);
        object_name := 'number_counter_' || replace(uuidv7()::text, '-', '');
        EXECUTE format('CREATE SEQUENCE platform.%I CACHE 1', object_name);
        PERFORM setval(format('platform.%I', object_name)::regclass, initial, false);
        EXECUTE format('REVOKE ALL ON SEQUENCE platform.%I FROM PUBLIC, wamn_app', object_name);
        PERFORM platform.save_number_counter_progress(object_name, nullif(initial - 1, 0));
        INSERT INTO platform.number_counter_state
            (sequence_id, counter, key_value, value, sequence_object)
        VALUES (target_sequence, counter_name, '', 1, object_name)
        ON CONFLICT (sequence_id, counter, key_value) DO UPDATE
        SET value = EXCLUDED.value, sequence_object = EXCLUDED.sequence_object
        WHERE move_existing;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'number counter cannot change allocation policy'
                USING ERRCODE = 'invalid_parameter_value';
        END IF;
    END LOOP;
END;
$$;
REVOKE ALL ON FUNCTION platform.ensure_number_counter_sequences(uuid, text[], boolean) FROM PUBLIC;

DROP FUNCTION IF EXISTS platform.set_pattern(uuid, text);

CREATE OR REPLACE FUNCTION platform.bump_counter(target_sequence uuid, target_counter text,
                                                 target_key text)
RETURNS bigint
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    allocated bigint;
    object_name name;
BEGIN
    SELECT c.sequence_object INTO object_name
      FROM platform.number_sequence AS s
      LEFT JOIN platform.number_counter_state AS c
        ON c.sequence_id = s.id AND c.counter = target_counter AND c.key_value = ''
     WHERE s.id = target_sequence AND s.app = (SELECT wamn_authority.current_app());
    IF NOT FOUND THEN
        RAISE EXCEPTION 'number sequence is unavailable to this application'
            USING ERRCODE = 'undefined_object';
    END IF;
    IF object_name IS NOT NULL THEN
        IF target_key IS DISTINCT FROM '' THEN
            RAISE EXCEPTION 'unkeyed number counter requires an empty key'
                USING ERRCODE = 'invalid_parameter_value';
        END IF;
        RETURN nextval(format('platform.%I', object_name)::regclass);
    END IF;

    INSERT INTO platform.number_counter_state AS c (sequence_id, counter, key_value, value)
    VALUES (target_sequence, target_counter, target_key, 2)
    ON CONFLICT (sequence_id, counter, key_value)
    DO UPDATE SET value = c.value + 1
    RETURNING c.value - 1 INTO allocated;
    RETURN allocated;
END;
$$;
REVOKE ALL ON FUNCTION platform.bump_counter(uuid, text, text) FROM PUBLIC;

CREATE OR REPLACE FUNCTION platform.assign_counter(target_sequence uuid, target_counter text,
                                                   target_key text)
RETURNS bigint
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    assigned bigint;
BEGIN
    IF NOT EXISTS (
        SELECT FROM platform.number_sequence AS s
        WHERE s.id = target_sequence AND s.app = (SELECT wamn_authority.current_app())
    ) THEN
        RAISE EXCEPTION 'number sequence is unavailable to this application'
            USING ERRCODE = 'undefined_object';
    END IF;
    IF target_key IS NULL THEN
        RAISE EXCEPTION 'per-key number counter requires a key'
            USING ERRCODE = '22004';
    END IF;
    IF target_key = '' THEN
        RAISE EXCEPTION 'per-key number counter requires a nonempty key'
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended(
        format('number_counter %s %s %s', target_sequence, target_counter, target_key), 0));
    SELECT c.value INTO assigned
      FROM platform.number_counter_state AS c
     WHERE c.sequence_id = target_sequence
       AND c.counter = target_counter
       AND c.key_value = target_key;
    IF assigned IS NOT NULL THEN
        RETURN assigned;
    END IF;
    INSERT INTO platform.number_counter_state AS c (sequence_id, counter, key_value, value)
    VALUES (target_sequence, target_counter, '', 2)
    ON CONFLICT (sequence_id, counter, key_value)
    DO UPDATE SET value = c.value + 1
    RETURNING c.value - 1 INTO assigned;
    INSERT INTO platform.number_counter_state (sequence_id, counter, key_value, value)
    VALUES (target_sequence, target_counter, target_key, assigned);
    RETURN assigned;
END;
$$;
REVOKE ALL ON FUNCTION platform.assign_counter(uuid, text, text) FROM PUBLIC;

CREATE OR REPLACE FUNCTION platform.set_counter(target_sequence uuid, target_counter text,
                                                target_key text, target_value bigint)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    caller platform.tx_identity := wamn_authority.current_identity();
    sequence_app text;
    object_name name;
    issued bigint;
BEGIN
    SELECT s.app INTO sequence_app
      FROM platform.number_sequence AS s
      WHERE s.id = target_sequence
      FOR SHARE;
    IF sequence_app IS NULL OR caller.app IS DISTINCT FROM sequence_app THEN
        RAISE EXCEPTION 'number sequence is unavailable to this application'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF split_part(caller.operation, '@', 1) IS DISTINCT FROM 'wamn-control:number-counter/set' THEN
        RAISE EXCEPTION 'operation cannot set a number counter'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF target_value IS NULL OR target_value < 1 THEN
        RAISE EXCEPTION 'number counter requires a value of 1 or more'
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
    SELECT c.sequence_object INTO object_name
      FROM platform.number_counter_state AS c
     WHERE c.sequence_id = target_sequence AND c.counter = target_counter
       AND c.key_value = target_key;
    IF object_name IS NOT NULL THEN
        -- Take the sequence's DDL lock before reading its last issued value.
        EXECUTE format('ALTER SEQUENCE platform.%I OWNED BY NONE', object_name);
        SELECT c.last_issued INTO issued
          FROM platform.number_counter AS c
         WHERE c.sequence_id = target_sequence AND c.counter = target_counter
           AND c.key_value = target_key;
        -- RESTART creates transaction-local storage. Set the bound value there
        -- so an aborted write-log claim also rolls back the restart.
        EXECUTE format('ALTER SEQUENCE platform.%I RESTART', object_name);
        PERFORM setval(format('platform.%I', object_name)::regclass, target_value, false);
        PERFORM platform.save_number_counter_progress(object_name, issued);
        RETURN;
    END IF;

    INSERT INTO platform.number_counter_state AS c (sequence_id, counter, key_value, value)
    VALUES (target_sequence, target_counter, target_key, target_value)
    ON CONFLICT (sequence_id, counter, key_value)
    DO UPDATE SET value = EXCLUDED.value;
END;
$$;
REVOKE ALL ON FUNCTION platform.set_counter(uuid, text, text, bigint) FROM PUBLIC;

CREATE OR REPLACE FUNCTION platform.set_pattern(target_sequence uuid, target_pattern text,
                                                sequence_counters text[], row_counters text[])
RETURNS boolean
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    caller platform.tx_identity := wamn_authority.current_identity();
    sequence_app text;
BEGIN
    SELECT s.app INTO sequence_app
      FROM platform.number_sequence AS s
      WHERE s.id = target_sequence
      FOR UPDATE;
    IF sequence_app IS NULL OR caller.app IS DISTINCT FROM sequence_app THEN
        RAISE EXCEPTION 'number sequence is unavailable to this application'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF split_part(caller.operation, '@', 1) IS DISTINCT FROM 'wamn-control:number-sequence/set' THEN
        RAISE EXCEPTION 'operation cannot set a number sequence pattern'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    -- Keep old sequence objects available to callers that read the old pattern.
    IF EXISTS (
        SELECT FROM platform.number_counter_state AS c
        WHERE c.sequence_id = target_sequence AND c.counter = ANY(row_counters)
          AND c.sequence_object IS NOT NULL
    ) THEN
        RETURN false;
    END IF;
    PERFORM platform.ensure_number_counter_sequences(target_sequence, sequence_counters);
    UPDATE platform.number_sequence AS s SET pattern = target_pattern WHERE s.id = target_sequence;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'number sequence is unavailable to this application'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN true;
END;
$$;
REVOKE ALL ON FUNCTION platform.set_pattern(uuid, text, text[], text[]) FROM PUBLIC;

CREATE FUNCTION platform.number_counter_patterns(target_sequence uuid)
RETURNS TABLE(pattern text, history_position bigint)
LANGUAGE sql STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT h.after->>'pattern', h.position
    FROM platform.number_sequence AS s
    JOIN platform.number_sequence_history AS h
      ON h.row_key = jsonb_build_object('id', s.id)
    WHERE s.id = target_sequence
      AND s.app = (SELECT wamn_authority.current_app())
      AND split_part((SELECT (wamn_authority.current_identity()).operation), '@', 1)
            = 'wamn-control:number-sequence/set'
      AND h.after ? 'pattern'
$$;
REVOKE ALL ON FUNCTION platform.number_counter_patterns(uuid) FROM PUBLIC;
