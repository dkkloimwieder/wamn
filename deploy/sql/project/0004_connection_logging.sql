ALTER TABLE platform.connection
    ADD COLUMN log_level text NOT NULL DEFAULT 'warn'
        CHECK (log_level IN ('trace', 'debug', 'info', 'warn', 'error', 'critical')),
    ADD COLUMN log_payload boolean NOT NULL DEFAULT true;
