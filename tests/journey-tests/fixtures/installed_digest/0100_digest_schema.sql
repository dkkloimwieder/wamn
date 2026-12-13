CREATE TABLE inventory.entry (
    id uuid CONSTRAINT entry_id_pkey PRIMARY KEY
);

INSERT INTO inventory.entry (id) VALUES (uuidv7());
