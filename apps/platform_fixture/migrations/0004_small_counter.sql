CREATE TABLE inventory.small_counter (
    id int4 GENERATED ALWAYS AS IDENTITY
        CONSTRAINT small_counter_id_pkey PRIMARY KEY,
    label text NOT NULL,
    edit_version int4 NOT NULL DEFAULT 1
);
