ALTER TABLE identity.nats_user
    ADD COLUMN device text CHECK (device IS NULL OR project IS NOT NULL);

CREATE UNIQUE INDEX nats_user_live_device
    ON identity.nats_user (issuer, org, env, project, device)
    WHERE device IS NOT NULL AND revoked_at IS NULL;
