-- Install in the project database and in the database used to describe package SQL.
CREATE OR REPLACE FUNCTION platform.render_number(sequence_name text, keys json, advance boolean)
RETURNS text
LANGUAGE plpgsql VOLATILE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    target_id uuid;
    parsed jsonb;
    field_name text;
    fields jsonb;
    counter record;
    counter_key text;
    counter_value bigint;
    digits text;
    rendered jsonb := '{}'::jsonb;
    utc_time timestamp := transaction_timestamp() AT TIME ZONE 'UTC';
BEGIN
    IF keys IS NULL OR json_typeof(keys) <> 'object' THEN
        RAISE EXCEPTION 'number keys must be a JSON object' USING ERRCODE = '22023';
    END IF;
    IF EXISTS (SELECT FROM json_each(keys) GROUP BY key HAVING count(*) > 1) THEN
        RAISE EXCEPTION 'number key is given twice' USING ERRCODE = '22023';
    END IF;
    SELECT s.id, s.pattern_parts INTO target_id, parsed
    FROM platform.number_sequence AS s
    WHERE s.app = (SELECT wamn_authority.current_app()) AND s.name = sequence_name;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'number sequence is unavailable to this application'
            USING ERRCODE = '42704';
    END IF;
    fields := keys::jsonb;
    FOR field_name IN SELECT jsonb_array_elements_text(parsed->'fields') LOOP
        IF jsonb_typeof(fields->field_name) = 'null' THEN
            RAISE EXCEPTION 'required number key is null' USING ERRCODE = '22004';
        END IF;
        IF jsonb_typeof(fields->field_name) IS DISTINCT FROM 'string'
           OR fields->>field_name = '' THEN
            RAISE EXCEPTION 'required number key must be nonempty text' USING ERRCODE = '22023';
        END IF;
    END LOOP;

    -- The parser orders counters by name and puts each key counter before its users.
    FOR counter IN
        SELECT c.*
        FROM jsonb_array_elements(parsed->'counters') WITH ORDINALITY AS ordered(part, position)
        CROSS JOIN LATERAL jsonb_to_record(ordered.part) AS c(
            name text, key_field text, key_counter text, key_date text,
            per boolean, sequence boolean, width integer, pad text, hex boolean
        )
        ORDER BY ordered.position
    LOOP
        counter_key := coalesce(fields->>counter.key_field, rendered->>counter.key_counter,
                                to_char(utc_time, counter.key_date), '');
        IF advance AND NOT counter.per THEN
            counter_value := platform.bump_counter(target_id, counter.name, counter_key);
        ELSE
            SELECT CASE WHEN counter.sequence THEN c.last_issued
                        WHEN counter.per THEN c.value
                        ELSE nullif(c.value, 1) - 1 END
            INTO counter_value
            FROM platform.number_counter AS c
            WHERE c.sequence_id = target_id AND c.counter = counter.name
              AND c.key_value = counter_key;
            IF advance AND counter_value IS NULL THEN
                counter_value := platform.assign_counter(target_id, counter.name, counter_key);
            END IF;
        END IF;
        IF counter_value IS NULL THEN
            RETURN NULL;
        END IF;
        digits := CASE WHEN counter.hex THEN upper(to_hex(counter_value))
                       ELSE counter_value::text END;
        rendered := rendered || jsonb_build_object(
            counter.name, repeat(counter.pad, greatest(counter.width - length(digits), 0)) || digits
        );
    END LOOP;

    RETURN (
        SELECT string_agg(coalesce(part->>'literal', fields->>(part->>'field'),
                                   rendered->>(part->>'counter'), to_char(utc_time, part->>'date')),
                          '' ORDER BY position)
        FROM jsonb_array_elements(parsed->'parts') WITH ORDINALITY AS parts(part, position)
    );
END;
$$;
REVOKE ALL ON FUNCTION platform.render_number(text, json, boolean) FROM PUBLIC;

CREATE OR REPLACE FUNCTION platform.next_number(sequence_name text, keys json DEFAULT '{}')
RETURNS text
LANGUAGE sql VOLATILE SECURITY DEFINER
SET search_path = pg_catalog
RETURN platform.render_number(sequence_name, keys, true);
REVOKE ALL ON FUNCTION platform.next_number(text, json) FROM PUBLIC;

CREATE OR REPLACE FUNCTION platform.peek_number(sequence_name text, keys json DEFAULT '{}')
RETURNS text
LANGUAGE sql VOLATILE SECURITY DEFINER
SET search_path = pg_catalog
RETURN platform.render_number(sequence_name, keys, false);
REVOKE ALL ON FUNCTION platform.peek_number(text, json) FROM PUBLIC;
