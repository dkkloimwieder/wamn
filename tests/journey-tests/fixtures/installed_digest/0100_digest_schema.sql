CREATE TABLE digest_extra.entry (
    id uuid CONSTRAINT entry_id_pkey PRIMARY KEY
);

CREATE TABLE inventory.migration_entry (id uuid PRIMARY KEY);
INSERT INTO inventory.migration_entry VALUES (gen_random_uuid());
