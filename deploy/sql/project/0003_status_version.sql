-- Existing copies predate the first versioned snapshot.
ALTER TABLE platform.env ADD COLUMN version bigint NOT NULL DEFAULT -1;
