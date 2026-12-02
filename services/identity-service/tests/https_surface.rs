//! Parsing and redaction for identity database configuration.

use wamn_identity_service::IdentityConfig;

const ISSUER: &str = "https://identity.service.internal";
const PASSWORD: &str = "identity-surface-fixture-secret";

#[tokio::test]
async fn validated_configuration_debug_does_not_disclose_database_credentials() {
    let url = format!("postgres://wamn_identity_issuer_login:{PASSWORD}@127.0.0.1/wamn_system");
    let config = IdentityConfig::new(ISSUER, &url)
        .await
        .expect("valid identity configuration");
    assert!(!format!("{config:?}").contains(PASSWORD));
    assert!(!format!("{config:?}").contains(&url));

    let malformed =
        format!("postgres://wamn_identity_issuer_login:{PASSWORD}@127.0.0.1:invalid/wamn_system");
    let error = IdentityConfig::new(ISSUER, &malformed)
        .await
        .expect_err("invalid database URL");
    assert!(!format!("{error:?} {error}").contains(PASSWORD));
    assert!(!format!("{error:?} {error}").contains(&malformed));
}
