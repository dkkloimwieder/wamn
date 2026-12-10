use std::sync::Arc;

use anyhow::Context as _;
use wamn_identity_protocol::AuthorityClass;
use wamn_postgres::{CredentialProvider, GuestConnection, ResolvedCredential, WamnPostgres};
use wamn_registry::{ProjectEnvKey, ProjectId};
use wamn_test_infrastructure::database::Project;

pub(crate) const TIMEOUT_MS: u32 = 5000;

pub(crate) struct LocalGuestCredential(pub ResolvedCredential);

#[async_trait::async_trait]
impl CredentialProvider for LocalGuestCredential {
    async fn resolve(
        &self,
        _project: &ProjectId,
        class: AuthorityClass,
        _project_env_key: Option<&ProjectEnvKey>,
    ) -> anyhow::Result<Option<ResolvedCredential>> {
        Ok((class == AuthorityClass::GuestSql).then(|| self.0.clone()))
    }
}

pub(super) struct TestGuestPool {
    postgres: WamnPostgres,
    key: ProjectEnvKey,
}

impl TestGuestPool {
    pub(super) fn new(project: &Project) -> anyhow::Result<Self> {
        Self::with_url(project, project.login_url(wamn_role::APP_LOGIN)?)
    }

    /// A pool of the app login that connects to `url`.
    pub(super) fn with_url(project: &Project, url: url::Url) -> anyhow::Result<Self> {
        let config = ResolvedCredential {
            database_url: url.into(),
            guest_pool_max_size: 1,
            platform_pool_max_size: 1,
            wait_timeout_ms: 5000,
            statement_timeout_ms: TIMEOUT_MS,
        };
        let key = wamn_registry::name::project_database_key(&project.database)
            .context("the test database name includes its project coordinates")?;
        Ok(Self {
            postgres: WamnPostgres::with_provider(Arc::new(LocalGuestCredential(config))),
            key,
        })
    }

    pub(super) async fn acquire(&self) -> anyhow::Result<GuestConnection> {
        let (connection, _) = self
            .postgres
            .checkout_guest_sql(&self.key.triple().project, &self.key)
            .await?;
        Ok(connection)
    }
}
