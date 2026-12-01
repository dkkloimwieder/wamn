//! Redaction and authority validation for identity database configuration.

use wamn_identity_service::IdentityConfig;
use wamn_role::IDENTITY_ISSUER_LOGIN;

const ISSUER: &str = "https://identity.service.internal";
const PASSWORD: &str = "identity-surface-fixture-secret";

#[tokio::test]
async fn validated_configuration_debug_does_not_disclose_database_credentials() {
    let url = format!("postgres://{IDENTITY_ISSUER_LOGIN}:{PASSWORD}@127.0.0.1/wamn_system");
    let config = IdentityConfig::new(ISSUER, &url)
        .await
        .expect("targeted configuration");
    assert!(!format!("{config:?}").contains(PASSWORD));
    assert!(!format!("{config:?}").contains(&url));
    let refused = format!("postgres://wamn_system:{PASSWORD}@unreachable.invalid/wamn_system");
    let error = IdentityConfig::new(ISSUER, &refused)
        .await
        .expect_err("owner refused before any socket");
    assert!(!format!("{error:?} {error}").contains(PASSWORD));
    assert!(!format!("{error:?} {error}").contains(&refused));
}
