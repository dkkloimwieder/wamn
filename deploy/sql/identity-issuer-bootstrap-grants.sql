-- Grant access during control store installation.
GRANT EXECUTE ON FUNCTION platform.prune_tx_identity() TO wamn_identity_issuer;
GRANT SELECT, INSERT ON identity.nats_user TO wamn_identity_issuer;
GRANT UPDATE (issued_at, revoked_at) ON identity.nats_user TO wamn_identity_issuer;
GRANT INSERT (event_type, outcome, principal_id, attempted_email,
              ip_address, ip_source, peer_ip_address, org, failure_summary,
              login_id, session_jti, workload)
    ON identity.authentication_event TO wamn_identity_issuer;
