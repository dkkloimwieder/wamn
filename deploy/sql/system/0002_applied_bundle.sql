-- The existing history trigger includes this field in its JSON row images.
ALTER TABLE registry.env ADD COLUMN applied_bundle_digest text
    CHECK (applied_bundle_digest ~ '^sha256:[0-9a-f]{64}$');

INSERT INTO registry.platform_event_type (code, label) VALUES ('env_refresh', 'Refresh env');

CREATE UNIQUE INDEX platform_event_started_command_id
    ON provisioning.platform_event (command_id) WHERE outcome = 'started';
CREATE UNIQUE INDEX platform_event_terminal_command_id
    ON provisioning.platform_event (command_id) WHERE outcome <> 'started';
