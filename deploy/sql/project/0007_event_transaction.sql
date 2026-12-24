CREATE FUNCTION wamn_authority.event_transaction() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE
    actor uuid := wamn_authority.current_principal_id();
BEGIN
    IF actor IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'actor-required';
    END IF;
    PERFORM pg_logical_emit_message(true, 'wamn.transaction',
        json_strip_nulls(json_build_object(
            'user', actor, 'app', NULLIF(wamn_authority.current_app(), ''), 'depth', 0
        ))::text);
    PERFORM set_config('wamn.transaction_sent', '1', true);
    RETURN NULL;
END
$$;
REVOKE ALL ON FUNCTION wamn_authority.event_transaction() FROM PUBLIC;
