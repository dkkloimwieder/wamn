use std::sync::Arc;

use wamn_identity_protocol::AuthorityClass;
use wamn_registry::DEFAULT_PROJECT;

use super::Authorization;
use wamn_postgres::{CheckoutError, CredentialProvider, ResolvedCredential, WamnPostgres};

/// A provider that RECORDS which authority class each resolution was asked
/// for, and names no credential for any of them.
///
/// `Ok(None)` is what keeps the test hermetic: `ensure_pool` refuses on the
/// spot, so the class under test is observed with no pool built and no socket
/// opened.
#[derive(Default)]
struct RecordingProvider {
    asked: std::sync::Mutex<Vec<AuthorityClass>>,
}

#[async_trait::async_trait]
impl CredentialProvider for RecordingProvider {
    async fn resolve(
        &self,
        _project: &wamn_registry::ProjectId,
        class: AuthorityClass,
        _project_env_key: Option<&wamn_registry::ProjectEnvKey>,
    ) -> anyhow::Result<Option<ResolvedCredential>> {
        self.asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(class);
        Ok(None)
    }
}

#[tokio::test]
async fn failed_user_operation_permission_reads_retry_with_platform_authority() {
    let provider = Arc::new(RecordingProvider::default());
    let pools = Arc::new(WamnPostgres::with_provider(Arc::clone(&provider) as _));
    let authorization = Authorization::new(pools);
    let mut app = wamn_app::app_config::AppConfig {
        org: "org".parse().unwrap(),
        project: (*DEFAULT_PROJECT).clone(),
        env: "a".parse().unwrap(),
        app: "app".parse().unwrap(),
        grant_cache_seconds: 0,
        screen_topics: std::collections::BTreeMap::new(),
        connections: Vec::new(),
        components: Vec::new(),
    };
    let project_env_key = wamn_registry::project_env_key(&app.org, &app.project, &app.env);
    let principal_id = "00000000-0000-0000-0000-000000000019"
        .parse()
        .expect("user UUID");

    for lifetime in [0, 1] {
        app.grant_cache_seconds = lifetime;
        authorization.configure_app(&app).unwrap();
        for _ in 0..2 {
            let error = authorization
                .user_operation_permissions(&DEFAULT_PROJECT, &project_env_key, &principal_id)
                .await
                .expect_err("a provider that names no credential resolves nothing");
            assert!(error.downcast_ref::<CheckoutError>().is_some());
        }
    }

    let asked = provider
        .asked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(asked.as_slice(), [AuthorityClass::Platform; 4]);
}
