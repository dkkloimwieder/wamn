-- Install once in the project setup transaction.
ALTER TABLE platform.number_sequence ADD COLUMN pattern_parts jsonb;
DROP TRIGGER wamn_record_history_log ON platform.number_sequence;
CREATE TRIGGER wamn_record_history_log AFTER INSERT OR UPDATE OR DELETE
    ON platform.number_sequence FOR EACH ROW
    EXECUTE FUNCTION wamn_history.log_row_change('unlimited', 'pattern_parts');
DROP FUNCTION IF EXISTS platform.set_pattern(uuid, text, text[], text[]);

CREATE OR REPLACE FUNCTION platform.set_pattern(target_sequence uuid, target_pattern text,
                                                target_parts jsonb,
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
    UPDATE platform.number_sequence AS s SET pattern = target_pattern, pattern_parts = target_parts
    WHERE s.id = target_sequence;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'number sequence is unavailable to this application'
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN true;
END;
$$;
REVOKE ALL ON FUNCTION platform.set_pattern(uuid, text, jsonb, text[], text[]) FROM PUBLIC;
