CREATE TABLE digest_extra.entry (
    id uuid CONSTRAINT entry_id_pkey PRIMARY KEY
);

INSERT INTO digest_extra.entry (id) VALUES (uuidv7());
