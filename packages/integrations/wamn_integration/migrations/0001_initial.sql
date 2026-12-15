CREATE TABLE wamn_integration.setting (
    key text CONSTRAINT setting_key_pkey PRIMARY KEY,
    value jsonb NOT NULL
);
CREATE TABLE wamn_integration.log (
    delivery_id text NOT NULL,
    record_id text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CONSTRAINT log_delivery_id_record_id_pkey PRIMARY KEY (delivery_id, record_id)
);
