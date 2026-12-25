CREATE TABLE inventory.topic_message (
    id bigint GENERATED ALWAYS AS IDENTITY CONSTRAINT topic_message_id_pkey PRIMARY KEY,
    message_id text NOT NULL,
    app text NOT NULL,
    topic text NOT NULL,
    body text NOT NULL
);
