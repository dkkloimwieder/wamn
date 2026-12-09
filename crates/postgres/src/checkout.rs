use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use sqlx::Connection as _;
use sqlx::postgres::PgPoolOptions;
use tracing::Instrument as _;
use wamn_identity_protocol::AuthorityClass;
use wamn_registry::ProjectId;

use crate::WamnPostgres;
use crate::pool::{
    Object, POOL_PING_IDLE_TIME, PoolKey, ProjectPool, ResolvedCredential, destroy_connection,
};

/// A failure to obtain a connection for a project and authority class.
#[derive(Debug)]
pub struct CheckoutError {
    type_: CheckoutErrorType,
    project: ProjectId,
    class: AuthorityClass,
    source: Option<Arc<anyhow::Error>>,
}

#[derive(Debug, Clone, Copy)]
enum CheckoutErrorType {
    MissingCredentials,
    CredentialResolution,
    CredentialIdentity,
    PoolBuild,
    PoolAcquire,
}

impl CheckoutError {
    fn new(
        type_: CheckoutErrorType,
        project: &ProjectId,
        class: AuthorityClass,
        source: Option<anyhow::Error>,
    ) -> Self {
        Self {
            type_,
            project: project.clone(),
            class,
            source: source.map(Arc::new),
        }
    }
}

impl Clone for CheckoutError {
    fn clone(&self) -> Self {
        Self {
            type_: self.type_,
            project: self.project.clone(),
            class: self.class,
            source: self.source.as_ref().map(Arc::clone),
        }
    }
}

impl fmt::Display for CheckoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "PostgreSQL checkout failed for {} ({}): {:?}",
            self.project,
            self.class.as_str(),
            self.type_,
        )
    }
}

impl std::error::Error for CheckoutError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(anyhow::Error::as_ref)
    }
}

impl WamnPostgres {
    /// Build one SQLx pool for the selected login and database.
    async fn build_pool(
        cfg: &ResolvedCredential,
        class: AuthorityClass,
        ping_idle_time: Duration,
    ) -> anyhow::Result<sqlx::PgPool> {
        let options = crate::connect_options(&cfg.database_url).await?;
        let timeout = cfg.statement_timeout_ms.to_string();
        let size = u32::try_from(match class {
            AuthorityClass::GuestSql => cfg.guest_pool_max_size,
            AuthorityClass::Platform => cfg.platform_pool_max_size,
        })?;
        Ok(PgPoolOptions::new()
            .max_connections(size)
            .acquire_timeout(Duration::from_millis(cfg.wait_timeout_ms))
            .test_before_acquire(false)
            .before_acquire(move |connection, metadata| {
                Box::pin(async move {
                    if metadata.idle_for > ping_idle_time {
                        connection
                            .ping()
                            .instrument(tracing::info_span!("wamn.postgres.ping"))
                            .await?;
                    }
                    Ok(true)
                })
            })
            .after_connect(move |connection, _| {
                let timeout = timeout.clone();
                Box::pin(async move {
                    sqlx::query("SELECT set_config('statement_timeout', $1, false)")
                        .bind(timeout)
                        .execute(connection)
                        .instrument(tracing::info_span!("wamn.postgres.configure_connection"))
                        .await?;
                    Ok(())
                })
            })
            .connect_lazy_with(options))
    }

    pub(super) async fn ensure_pool(
        &self,
        class: AuthorityClass,
        project: &wamn_registry::ProjectId,
        project_env_key: Option<&wamn_registry::ProjectEnvKey>,
    ) -> Result<Arc<ProjectPool>, CheckoutError> {
        // A host rebind must not retire pools while a checkout builds one from the old credentials.
        let _binding = if let Some(config) = self.host_projects.get(project) {
            Some(config.binding.read().await)
        } else {
            None
        };
        let failure = |type_, source| CheckoutError::new(type_, project, class, source);
        let cfg = match self.provider.resolve(project, class, project_env_key).await {
            Ok(Some(c)) => c,
            Ok(None) => {
                tracing::warn!(
                    project = %project,
                    class = class.as_str(),
                    "wamn:postgres: no credentials for project"
                );
                return Err(failure(CheckoutErrorType::MissingCredentials, None));
            }
            Err(e) => {
                tracing::warn!(
                    project = %project,
                    class = class.as_str(),
                    error = %e,
                    "wamn:postgres: credential resolution failed"
                );
                return Err(failure(CheckoutErrorType::CredentialResolution, Some(e)));
            }
        };
        let (login, _) = crate::identity(&cfg.database_url)
            .await
            .map_err(|error| failure(CheckoutErrorType::CredentialIdentity, Some(error)))?;
        let key = PoolKey::new(project, login);
        if let Some(pool) = self
            .pools
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
        {
            return Ok(Arc::clone(pool));
        }
        let pp = match Self::build_pool(&cfg, class, POOL_PING_IDLE_TIME).await {
            Ok(pool) => Arc::new(ProjectPool {
                guest_statements: crate::GuestStatementCache::new(
                    pool.options().get_max_connections(),
                ),
                pool,
                statement_timeout_ms: cfg.statement_timeout_ms,
            }),
            Err(e) => {
                tracing::warn!(
                    project = %project,
                    class = class.as_str(),
                    error = %e,
                    "wamn:postgres: pool build failed"
                );
                return Err(failure(CheckoutErrorType::PoolBuild, Some(e)));
            }
        };
        let mut w = self
            .pools
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Arc::clone(w.entry(key).or_insert(pp)))
    }

    pub fn destroy(&self, obj: Object) {
        destroy_connection(obj);
    }

    async fn checkout_class(
        &self,
        class: AuthorityClass,
        project: &wamn_registry::ProjectId,
        project_env_key: Option<&wamn_registry::ProjectEnvKey>,
    ) -> Result<(Object, Arc<ProjectPool>), CheckoutError> {
        async {
            let pp = self.ensure_pool(class, project, project_env_key).await?;
            let obj = pp.pool.acquire().await.map_err(|e| {
                tracing::warn!(
                    project = %project,
                    class = class.as_str(),
                    error = %e,
                    "wamn:postgres pool checkout failed"
                );
                CheckoutError::new(
                    CheckoutErrorType::PoolAcquire,
                    project,
                    class,
                    Some(e.into()),
                )
            })?;
            Ok((obj, pp))
        }
        .instrument(tracing::info_span!(
            "wamn.postgres.acquire",
            wamn.authority_class = class.as_str(),
        ))
        .await
    }

    /// Acquire a connection for guest-visible `wamn:postgres` calls.
    ///
    /// Checkout uses [`AuthorityClass::GuestSql`] and a credential for the given
    /// project and project environment key.
    pub async fn checkout_guest(
        &self,
        project: &wamn_registry::ProjectId,
        project_env_key: &wamn_registry::ProjectEnvKey,
    ) -> Result<(Object, Arc<ProjectPool>), CheckoutError> {
        self.checkout_class(AuthorityClass::GuestSql, project, Some(project_env_key))
            .await
    }

    /// Acquire a connection reserved for host-owned platform work.
    ///
    /// Checkout uses [`AuthorityClass::Platform`] without a project environment key.
    pub async fn checkout_platform(
        &self,
        project: &wamn_registry::ProjectId,
    ) -> Result<(Object, Arc<ProjectPool>), CheckoutError> {
        self.checkout_class(AuthorityClass::Platform, project, None)
            .await
    }
}

#[cfg(test)]
#[path = "../tests/internal/checkout_live.rs"]
mod checkout_live;
