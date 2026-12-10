//! Connection pools keyed by project and login, credential resolution, and teardown.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use anyhow::Context as _;
use sqlx::PgPool;
pub type Object = sqlx::pool::PoolConnection<sqlx::Postgres>;

use wamn_identity_protocol::AuthorityClass;

/// Maximum number of platform connections per host and project.
pub const HOST_PLATFORM_POOL_MAX_SIZE: usize = 8;
pub(super) const POOL_PING_IDLE_TIME: Duration = Duration::from_secs(1);

// ---------------------------------------------------------------------------
// Credential resolution (per-project connection + policy)
// ---------------------------------------------------------------------------

/// The credentials that one project configures by authority class.
///
/// Resolution requires a credential for the requested class. The caller
/// selects the class in code and the configuration supplies its login.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ClassCredentials {
    urls: HashMap<AuthorityClass, String>,
}

impl fmt::Debug for ClassCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClassCredentials")
            .finish_non_exhaustive()
    }
}

impl ClassCredentials {
    /// Name one class's own credential, replacing any previous entry.
    #[must_use]
    pub fn with_class(mut self, class: AuthorityClass, url: impl Into<String>) -> Self {
        self.urls.insert(class, url.into());
        self
    }

    /// The url this class authenticates with, or `None` when it has none.
    pub fn url(&self, class: AuthorityClass) -> Option<&str> {
        self.urls.get(&class).map(String::as_str)
    }
}

/// Each project has its own database, pools, and statement timeout.
/// Each authority class uses a separate login.
#[derive(Clone)]
pub struct ProjectConfig {
    pub credentials: ClassCredentials,
    pub guest_pool_max_size: usize,
    pub platform_pool_max_size: usize,
    pub wait_timeout_ms: u64,
    pub statement_timeout_ms: u32,
}

impl fmt::Debug for ProjectConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProjectConfig")
            .finish_non_exhaustive()
    }
}

impl ProjectConfig {
    /// This class's credential, carrying the project's policy. `None` = the
    /// class has no configured credential and the caller must refuse.
    pub fn select(&self, class: AuthorityClass) -> Option<ResolvedCredential> {
        Some(ResolvedCredential {
            database_url: self.credentials.url(class)?.to_string(),
            guest_pool_max_size: self.guest_pool_max_size,
            platform_pool_max_size: self.platform_pool_max_size,
            wait_timeout_ms: self.wait_timeout_ms,
            statement_timeout_ms: self.statement_timeout_ms,
        })
    }
}

/// One authority class's resolved connection + the project policy that travels
/// with every call made against it.
#[derive(Clone)]
pub struct ResolvedCredential {
    pub database_url: String,
    pub guest_pool_max_size: usize,
    pub platform_pool_max_size: usize,
    pub wait_timeout_ms: u64,
    pub statement_timeout_ms: u32,
}

impl fmt::Debug for ResolvedCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedCredential")
            .finish_non_exhaustive()
    }
}

/// Resolves the database credentials and policy for a host-selected project.
#[async_trait::async_trait]
pub trait CredentialProvider: Send + Sync {
    /// `Ok(Some)` = resolved; `Ok(None)` = unknown project (the caller returns
    /// `connection-unavailable`); `Err` = provider failure (also surfaced as
    /// `connection-unavailable`, logged).
    ///
    /// The host selects `class`. Resolution fails if the project has no login
    /// for that class.
    ///
    /// Guest SQL requires a `project_env_key` that matches the credential.
    /// Host-owned platform work passes `None`.
    async fn resolve(
        &self,
        project: &wamn_registry::ProjectId,
        class: AuthorityClass,
        project_env_key: Option<&wamn_registry::ProjectEnvKey>,
    ) -> anyhow::Result<Option<ResolvedCredential>>;
}

/// Stores database credentials by project.
/// Credential lookup returns no match for an unlisted project.
#[derive(Default)]
pub struct StaticCredentialProvider {
    projects: HashMap<wamn_registry::ProjectId, ProjectConfig>,
}

impl fmt::Debug for StaticCredentialProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StaticCredentialProvider")
            .finish_non_exhaustive()
    }
}

impl StaticCredentialProvider {
    /// Use the supplied configuration for each listed project.
    pub fn new(projects: HashMap<wamn_registry::ProjectId, ProjectConfig>) -> Self {
        Self { projects }
    }

    pub(super) fn project_credentials(
        &self,
        project: &wamn_registry::ProjectId,
    ) -> Option<&ClassCredentials> {
        self.projects.get(project).map(|config| &config.credentials)
    }

    /// Register a project's explicit credentials without changing other projects.
    pub fn insert(&mut self, project: wamn_registry::ProjectId, config: ProjectConfig) {
        self.projects.insert(project, config);
    }

    pub(super) fn select(
        &self,
        project: &wamn_registry::ProjectId,
        class: AuthorityClass,
    ) -> anyhow::Result<Option<ResolvedCredential>> {
        self.projects
            .get(project)
            .map(|config| {
                config.select(class).with_context(|| {
                    format!(
                        "project {project:?} names no credential for authority class {class}; refusing \
                         rather than authenticating as another authority's login"
                    )
                })
            })
            .transpose()
    }
}

#[async_trait::async_trait]
impl CredentialProvider for StaticCredentialProvider {
    /// Select the login for the requested authority class.
    ///
    /// Guest SQL credentials must match the project environment key and the
    /// database endpoint.
    async fn resolve(
        &self,
        project: &wamn_registry::ProjectId,
        class: AuthorityClass,
        project_env_key: Option<&wamn_registry::ProjectEnvKey>,
    ) -> anyhow::Result<Option<ResolvedCredential>> {
        validate_credential(
            self.select(project, class)?,
            project,
            class,
            project_env_key,
        )
        .await
    }
}

pub(super) async fn validate_credential(
    selected: Option<ResolvedCredential>,
    project: &wamn_registry::ProjectId,
    class: AuthorityClass,
    project_env_key: Option<&wamn_registry::ProjectEnvKey>,
) -> anyhow::Result<Option<ResolvedCredential>> {
    let Some(resolved) = selected else {
        return Ok(None);
    };
    if class == AuthorityClass::GuestSql {
        let key = project_env_key.context("guest SQL requires a project coordinate")?;
        let triple = key.triple();
        let options: sqlx::postgres::PgConnectOptions =
            crate::connection_options::configuration(&resolved.database_url)
                .await?
                .parse()?;
        let database = options
            .get_database()
            .context("project database is absent")?;
        anyhow::ensure!(
            &triple.project == project
                && options.get_username() == wamn_role::APP_LOGIN
                && wamn_registry::name::project_database_key(database).as_ref() == Some(key)
                && options.get_host()
                    == wamn_registry::name::project_database_host(
                        database,
                        &wamn_registry::name::env_key(&triple.org, &triple.env),
                    )
                && options.get_port() == 5432
                && options.get_socket().is_none(),
            "the {class} credential does not match project {key} and its database endpoint"
        );
    }
    Ok(Some(resolved))
}

// ---------------------------------------------------------------------------
// Pools
// ---------------------------------------------------------------------------

/// A pool belongs to one project and authenticated login.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct PoolKey {
    pub(super) project: wamn_registry::ProjectId,
    login: wamn_role::LoginName,
}

impl PoolKey {
    pub(super) fn new(project: &wamn_registry::ProjectId, login: wamn_role::LoginName) -> Self {
        Self {
            project: project.clone(),
            login,
        }
    }
}

/// An open project pool and the statement timeout applied to its transactions.
#[derive(Debug)]
pub struct ProjectPool {
    pub(super) pool: PgPool,
    pub(super) retiring: tokio::sync::watch::Sender<bool>,
    pub statement_timeout_ms: u32,
    pub guest_statements: crate::GuestStatementCache,
}

/// Discard a connection whose transaction outcome or session state is unknown.
pub fn destroy_connection(obj: Object) {
    drop(obj.detach());
}

/// Names the shape only: the credential provider and the live pools carry
/// connection material that must not reach a log.
impl std::fmt::Debug for WamnPostgres {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WamnPostgres")
            .finish_non_exhaustive()
    }
}

/// Owns the configured project logins and their lazily opened pools.
pub struct WamnPostgres {
    /// Resolves a project id → its database connection + policy.
    pub(super) provider: Arc<dyn CredentialProvider>,
    pub(super) host_projects:
        std::collections::BTreeMap<wamn_registry::ProjectId, crate::host_project::HostProject>,
    pub(super) host_credentials: Option<Arc<crate::host_project::HostCredentials>>,
    pub(super) drain: Arc<PoolDrain>,
    pub(super) pools: Arc<RwLock<Pools>>,
}

#[derive(Default)]
pub(super) struct Pools {
    pub(super) active: HashMap<PoolKey, Arc<ProjectPool>>,
    pub(super) retiring: Vec<Arc<ProjectPool>>,
}

#[derive(Default)]
pub(super) struct PoolDrain {
    pub(super) deadline: OnceLock<tokio::time::Instant>,
    pub(super) started: tokio::sync::Notify,
}

impl WamnPostgres {
    /// Pools for an explicit [`CredentialProvider`] (multi-project / tests).
    pub fn with_provider(provider: Arc<dyn CredentialProvider>) -> Self {
        Self {
            provider,
            host_projects: std::collections::BTreeMap::new(),
            host_credentials: None,
            drain: Arc::default(),
            pools: Arc::default(),
        }
    }

    /// Projects configured with host-owned database logins.
    pub fn host_projects(&self) -> impl Iterator<Item = &wamn_registry::ProjectId> {
        self.host_projects.keys()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wamn_registry::DEFAULT_PROJECT;

    /// A guest credential for `project_env_key`, named the way a host binds one:
    /// the application login on the primary of the project's database.
    fn guest_url(project_env_key: &str) -> String {
        let key: wamn_registry::ProjectEnvKey = project_env_key.parse().unwrap();
        let triple = key.triple();
        let database = wamn_registry::name::project_env_database_name(
            &triple.org,
            &triple.project,
            &triple.env,
            &"a1b2c3d4".parse().unwrap(),
        );
        format!(
            "postgres://{}:pw@{}:5432/{database}",
            wamn_role::APP_LOGIN,
            wamn_registry::name::project_database_host(
                &database,
                &wamn_registry::name::env_key(&triple.org, &triple.env),
            )
        )
    }

    /// The guest and platform credentials that a host binds for one project.
    fn credentials(project_env_key: &str) -> ClassCredentials {
        ClassCredentials::default()
            .with_class(AuthorityClass::GuestSql, guest_url(project_env_key))
            .with_class(
                AuthorityClass::Platform,
                format!("postgres://{}:pw@db/project", wamn_role::PLATFORM_LOGIN),
            )
    }

    /// Resolve the guest credential only for its own project environment key.
    #[tokio::test]
    async fn a_guest_credential_resolves_for_its_own_project_env_key_and_no_other() {
        let mut provider = StaticCredentialProvider::default();
        provider.insert(
            DEFAULT_PROJECT.to_owned(),
            project_config(credentials("test--dev--default")),
        );
        assert!(
            provider
                .resolve(
                    &DEFAULT_PROJECT,
                    AuthorityClass::GuestSql,
                    Some(&"test--dev--default".parse().unwrap())
                )
                .await
                .expect("the credential's own project_env_key resolves")
                .is_some()
        );
        assert!(
            provider
                .resolve(
                    &DEFAULT_PROJECT,
                    AuthorityClass::GuestSql,
                    Some(&"evil--dev--default".parse().unwrap())
                )
                .await
                .is_err(),
            "a credential issued for another project_env_key must be REFUSED, not borrowed"
        );
        assert!(
            provider
                .resolve(&DEFAULT_PROJECT, AuthorityClass::GuestSql, None)
                .await
                .is_err(),
            "guest resolution without an project_env_key has no authority to validate"
        );
        // Platform classes are project-environment scoped, so the project_env_key is not
        // part of their binding and its absence is not an error.
        assert!(
            provider
                .resolve(&DEFAULT_PROJECT, AuthorityClass::Platform, None)
                .await
                .expect("platform resolution needs no project_env_key")
                .is_some()
        );
    }

    fn config(url: &str) -> ProjectConfig {
        project_config(ClassCredentials::default().with_class(AuthorityClass::Platform, url))
    }

    fn project_config(credentials: ClassCredentials) -> ProjectConfig {
        ProjectConfig {
            credentials,
            guest_pool_max_size: 1,
            platform_pool_max_size: 1,
            wait_timeout_ms: 1,
            statement_timeout_ms: 1,
        }
    }

    /// Match the project environment key against the selected guest credential.
    #[tokio::test]
    async fn the_guest_project_env_key_requirement_reads_the_credential_the_guest_would_connect_with()
     {
        let credentials = ClassCredentials::default()
            .with_class(AuthorityClass::Platform, guest_url("acme--dev--billing"))
            .with_class(AuthorityClass::GuestSql, guest_url("evil--dev--billing"));
        let mut projects = HashMap::new();
        projects.insert("billing".parse().unwrap(), project_config(credentials));
        let provider = StaticCredentialProvider::new(projects);

        assert!(
            provider
                .resolve(
                    &"billing".parse().unwrap(),
                    AuthorityClass::GuestSql,
                    Some(&"acme--dev--billing".parse().unwrap())
                )
                .await
                .is_err(),
            "the guest credential is issued for another project and must be REFUSED, \
             not borrowed — reading the platform credential here would admit a \
             cross-project read"
        );
        assert!(
            provider
                .resolve(
                    &"billing".parse().unwrap(),
                    AuthorityClass::GuestSql,
                    Some(&"evil--dev--billing".parse().unwrap())
                )
                .await
                .expect("the guest credential's own project resolves")
                .is_some()
        );
        assert!(
            provider
                .resolve(&"billing".parse().unwrap(), AuthorityClass::GuestSql, None)
                .await
                .is_err(),
            "guest resolution without a project has no authority to validate"
        );
        // The platform class is restricted to a project-environment: no project binding.
        assert!(
            provider
                .resolve(&"billing".parse().unwrap(), AuthorityClass::Platform, None)
                .await
                .expect("platform resolution needs no project")
                .is_some()
        );
    }

    /// Platform lookup tests project selection. The guest tests cover project binding.
    #[tokio::test]
    async fn an_unlisted_project_does_not_borrow_another_projects_credential() {
        let mut projects = HashMap::new();
        projects.insert(
            "billing".parse().unwrap(),
            config("postgres://wamn_app_billing:pw@db/billing"),
        );
        projects.insert(DEFAULT_PROJECT.to_owned(), config("postgres://d_a:pw@db/d"));
        let provider = StaticCredentialProvider::new(projects);

        assert!(
            provider
                .resolve(&"billing".parse().unwrap(), AuthorityClass::Platform, None)
                .await
                .expect("resolve billing")
                .is_some(),
            "a listed project must still resolve"
        );
        assert!(
            provider
                .resolve(
                    &"not-provisioned".parse().unwrap(),
                    AuthorityClass::Platform,
                    None
                )
                .await
                .expect("resolve unlisted")
                .is_none(),
            "an unlisted project must not borrow a credential"
        );
    }
}
