ALTER TABLE inventory.topic_message
    ALTER COLUMN app DROP NOT NULL,
    ADD COLUMN device text;
