-- The existing history trigger includes this field in its JSON row images.
ALTER TABLE registry.env ADD COLUMN applied_inputs_digest text
    CHECK (applied_inputs_digest ~ '^sha256:[0-9a-f]{64}$');
