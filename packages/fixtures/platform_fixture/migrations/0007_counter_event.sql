CREATE TABLE inventory.counter_event (
    id bigint GENERATED ALWAYS AS IDENTITY CONSTRAINT counter_event_id_pkey PRIMARY KEY,
    message_id text NOT NULL
);
