
CREATE FUNCTION __SCHEMA__.reject_immutable_row_change() RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION USING
        ERRCODE = '55000',
        MESSAGE = TG_TABLE_SCHEMA || '.' || TG_TABLE_NAME || ' is immutable';
END
$$;
REVOKE ALL ON FUNCTION __SCHEMA__.reject_immutable_row_change() FROM PUBLIC;

