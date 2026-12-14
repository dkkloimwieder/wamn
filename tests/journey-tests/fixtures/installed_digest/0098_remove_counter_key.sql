-- Only the failed deploy starts with a counter. Commit the key change in its own file.
DO $$
BEGIN
    IF EXISTS (SELECT FROM inventory.small_counter) THEN
        ALTER TABLE inventory.small_counter DROP CONSTRAINT small_counter_id_pkey;
    END IF;
END $$;
