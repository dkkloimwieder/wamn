use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use sqlx::Connection as _;
use sqlx::postgres::PgPoolOptions;
use tokio::time::Instant;
use tracing::Instrument as _;
use wamn_identity_protocol::AuthorityClass;
use wamn_registry::ProjectId;

use crate::pool::{
    Object, POOL_PING_IDLE_TIME, PoolKey, ProjectPool, ResolvedCredential, destroy_connection,
};
use crate::{DatabaseFault, WamnPostgres};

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

    /// The type of the failure for a host log.
    pub(crate) fn error_type(&self) -> &'static str {
        match self.type_ {
            CheckoutErrorType::MissingCredentials => "missing credentials",
            CheckoutErrorType::CredentialResolution => "credential resolution failed",
            CheckoutErrorType::CredentialIdentity => "credential identity failed",
            CheckoutErrorType::PoolBuild => "pool build failed",
            CheckoutErrorType::PoolAcquire => "pool acquire failed",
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

fn drain_ticks() -> tokio::time::Interval {
    let mut ticks = tokio::time::interval(Duration::from_millis(25));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticks
}

impl ProjectPool {
    async fn acquire(&self) -> Result<Object, sqlx::Error> {
        let mut retiring = self.retiring.subscribe();
        let acquired = tokio::select! {
            biased;
            _ = retiring.wait_for(|retiring| *retiring) => return Err(sqlx::Error::PoolClosed),
            result = self.pool.acquire() => result,
        };
        if *retiring.borrow() {
            return Err(sqlx::Error::PoolClosed);
        }
        acquired
    }

    fn close_idle(&self) {
        // SQLx runs each close independently and bounds it. A slow close
        // leaves the next scan free to collect other idle sessions.
        while let Some(mut connection) = self.pool.try_acquire() {
            connection.close_on_drop();
        }
    }
}

impl WamnPostgres {
    /// Close idle sessions while shutdown runs. Checked-out sessions close when
    /// returned, and checkout can still open connections for admitted work.
    /// Stop scanning by the shutdown deadline. Release callbacks stay active.
    pub async fn drain_until<T>(&self, deadline: Instant, shutdown: impl Future<Output = T>) -> T {
        let deadline = *self.drain.deadline.get_or_init(|| deadline);
        self.drain.started.notify_waiters();
        let mut shutdown = std::pin::pin!(shutdown);
        let mut deadline = std::pin::pin!(tokio::time::sleep_until(deadline));
        let mut ticks = drain_ticks();
        let mut result = None;
        loop {
            tokio::select! {
                biased;
                () = &mut deadline => return match result {
                    Some(result) => result,
                    None => shutdown.await,
                },
                _ = ticks.tick() => {
                    let pools = self.pools.read().expect("pool registry lock poisoned");
                    let mut open = false;
                    for pool in pools.active.values().chain(&pools.retiring) {
                        pool.close_idle();
                        open |= pool.pool.size() != 0;
                    }
                    if let Some(result) = result.take_if(|_| !open && pools.retiring.is_empty()) {
                        return result;
                    }
                }
                value = &mut shutdown, if result.is_none() => {
                    result = Some(value);
                    ticks.reset_immediately();
                },
            }
        }
    }

    pub(super) fn retire_project_pools(
        &self,
        project: &ProjectId,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let mut pools = self.pools.write().expect("pool registry lock poisoned");
        let retiring: Vec<_> = pools
            .active
            .extract_if(|key, _| key.project == *project)
            .map(|(_, pool)| pool)
            .collect();
        retiring
            .into_iter()
            .map(|pool| {
                pool.retiring.send_replace(true);
                pools.retiring.push(Arc::clone(&pool));
                let registry = Arc::clone(&self.pools);
                let drain = Arc::clone(&self.drain);
                tokio::spawn(async move {
                    let mut ticks = drain_ticks();
                    let scan = async {
                        // Pool::close disables try_acquire, then waits for every
                        // permit before it closes idle sessions. Collect those
                        // sessions first, including returns already in SQLx's ping.
                        while pool.pool.size() != 0 {
                            ticks.tick().await;
                            pool.close_idle();
                        }
                    };
                    let bound = async {
                        let started = drain.started.notified();
                        if drain.deadline.get().is_none() {
                            started.await;
                        }
                        let deadline = *drain.deadline.get().expect("pool drain started");
                        tokio::time::sleep_until(deadline).await;
                    };
                    tokio::select! {
                        () = scan => {},
                        () = bound => {},
                    }
                    // Finish closing a return that raced the last scan, even
                    // if the shutdown caller's deadline has passed.
                    pool.pool.close().await;
                    registry
                        .write()
                        .expect("pool registry lock poisoned")
                        .retiring
                        .retain(|retiring| !Arc::ptr_eq(retiring, &pool));
                })
            })
            .collect()
    }

    /// Build one SQLx pool for the selected login and database.
    async fn build_pool(
        &self,
        cfg: &ResolvedCredential,
        class: AuthorityClass,
        ping_idle_time: Duration,
    ) -> anyhow::Result<ProjectPool> {
        let options = crate::connect_options(&cfg.database_url).await?;
        let timeout = cfg.statement_timeout_ms.to_string();
        let size = u32::try_from(match class {
            AuthorityClass::GuestSql => cfg.guest_pool_max_size,
            AuthorityClass::Platform => cfg.platform_pool_max_size,
        })?;
        let (retiring, _) = tokio::sync::watch::channel(false);
        let drain_on_release = Arc::clone(&self.drain);
        let discard_idle = Arc::clone(&self.drain);
        let retire_on_release = retiring.clone();
        let pool = PgPoolOptions::new()
            .max_connections(size)
            .acquire_timeout(Duration::from_millis(cfg.wait_timeout_ms))
            .test_before_acquire(false)
            .after_release(move |_, _| {
                Box::pin(std::future::ready(Ok(drain_on_release
                    .deadline
                    .get()
                    .is_none()
                    && !*retire_on_release.borrow())))
            })
            .before_acquire(move |connection, metadata| {
                let draining = discard_idle.deadline.get().is_some();
                Box::pin(async move {
                    if draining {
                        return Ok(false);
                    }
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
            .connect_lazy_with(options);
        Ok(ProjectPool {
            pool,
            retiring,
            guest_statements: crate::GuestStatementCache::new(size),
            statement_timeout_ms: cfg.statement_timeout_ms,
        })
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
                let error = failure(CheckoutErrorType::CredentialResolution, Some(e));
                let fault = DatabaseFault::from(&error);
                tracing::warn!(
                    project = %project,
                    class = class.as_str(),
                    sqlstate = fault.sqlstate(),
                    error_type = fault.error_type(),
                    "wamn:postgres: credential resolution failed"
                );
                return Err(error);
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
            .active
            .get(&key)
        {
            return Ok(Arc::clone(pool));
        }
        let pp = match self.build_pool(&cfg, class, POOL_PING_IDLE_TIME).await {
            Ok(pool) => Arc::new(pool),
            Err(e) => {
                let error = failure(CheckoutErrorType::PoolBuild, Some(e));
                let fault = DatabaseFault::from(&error);
                tracing::warn!(
                    project = %project,
                    class = class.as_str(),
                    sqlstate = fault.sqlstate(),
                    error_type = fault.error_type(),
                    "wamn:postgres: pool build failed"
                );
                return Err(error);
            }
        };
        let mut w = self
            .pools
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Arc::clone(w.active.entry(key).or_insert(pp)))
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
            let mut pp = self.ensure_pool(class, project, project_env_key).await?;
            let mut acquired = pp.acquire().await;
            if matches!(acquired, Err(sqlx::Error::PoolClosed)) && *pp.retiring.borrow() {
                // Resolve again only after the stale acquisition has been cancelled.
                pp = self.ensure_pool(class, project, project_env_key).await?;
                acquired = pp.acquire().await;
            }
            let obj = acquired.map_err(|e| {
                let fault = DatabaseFault::from(&e);
                tracing::warn!(
                    project = %project,
                    class = class.as_str(),
                    sqlstate = fault.sqlstate(),
                    error_type = fault.error_type(),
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
