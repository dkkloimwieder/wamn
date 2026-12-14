DO $$
BEGIN
    IF EXISTS (SELECT FROM inventory.small_counter) THEN
        RAISE EXCEPTION 'cannot migrate existing counters';
    END IF;
END $$;
