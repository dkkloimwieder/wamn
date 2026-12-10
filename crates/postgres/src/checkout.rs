use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use sqlx::Connection as _;
use sqlx::postgres::PgPoolOptions;
use tokio::time::Instant;
use tracing::Instrument as _;
use wamn_identity_protocol::AuthorityClass;
use wamn_registry::ProjectId;

use crate::WamnPostgres;
use crate::guest_connect::GuestLogin;
use crate::guest_pool::{GuestConnection, GuestPoolSettings, LoginBudget, build_guest_pool};
use crate::pool::{
    Object, POOL_PING_IDLE_TIME, PoolKey, ProjectPool, ProjectPools, ResolvedCredential,
    destroy_connection,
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
    /// The class's login already has a pool of the other client type.
    LoginConflict,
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

fn drain_ticks() -> tokio::time::Interval {
    let mut ticks = tokio::time::interval(Duration::from_millis(25));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticks
}

pub(super) enum CheckedOut {
    Sqlx(Object),
    Guest(GuestConnection),
}

impl ProjectPool {
    async fn acquire(&self, guest_statement: bool) -> anyhow::Result<CheckedOut> {
        let mut retiring = self.retiring.subscribe();
        let acquired = tokio::select! {
            biased;
            _ = retiring.wait_for(|retiring| *retiring) => anyhow::bail!("project pool is retiring"),
            result = self.pool.acquire(guest_statement) => result?,
        };
        anyhow::ensure!(!*retiring.borrow(), "project pool is retiring");
        Ok(acquired)
    }
}

impl ProjectPools {
    async fn acquire(&self, guest_statement: bool) -> anyhow::Result<CheckedOut> {
        match self {
            Self::Platform(pool) => Ok(CheckedOut::Sqlx(pool.acquire().await?)),
            // Both clients of the guest login share its connection budget.
            Self::Guest {
                budget,
                statements,
                wait,
            } => {
                // Boxed: the budget loops would add their state to every checkout future.
                Box::pin(tokio::time::timeout(*wait, async {
                    Ok(if guest_statement {
                        CheckedOut::Guest(budget.acquire_guest(statements).await?)
                    } else {
                        CheckedOut::Sqlx(budget.acquire_read(statements).await?)
                    })
                }))
                .await?
            }
        }
    }

    /// Whether this pool holds the client type that the class uses.
    fn serves(&self, class: AuthorityClass) -> bool {
        matches!(
            (self, class),
            (Self::Platform(_), AuthorityClass::Platform)
                | (Self::Guest { .. }, AuthorityClass::GuestSql)
        )
    }

    fn size(&self) -> usize {
        match self {
            Self::Platform(pool) => pool.size() as usize,
            Self::Guest {
                budget, statements, ..
            } => budget.reads.size() as usize + statements.status().size,
        }
    }

    fn close_idle(&self) {
        let sqlx = match self {
            Self::Platform(pool) => pool,
            Self::Guest {
                budget, statements, ..
            } => {
                drop(statements.retain(|_, _| false));
                &budget.reads
            }
        };
        while let Some(mut connection) = sqlx.try_acquire() {
            connection.close_on_drop();
        }
    }

    async fn close(&self) {
        match self {
            Self::Platform(pool) => pool.close().await,
            Self::Guest {
                budget, statements, ..
            } => {
                statements.close();
                budget.reads.close().await;
                let mut ticks = drain_ticks();
                while statements.status().size != 0 {
                    ticks.tick().await;
                }
            }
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
                        pool.pool.close_idle();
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
                            pool.pool.close_idle();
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

    /// Build the pools for the selected login and database.
    async fn build_pool(
        &self,
        cfg: &ResolvedCredential,
        class: AuthorityClass,
        ping_idle_time: Duration,
    ) -> anyhow::Result<ProjectPool> {
        // One resolution of the guest login serves both of its clients.
        let (options, guest) = match class {
            AuthorityClass::Platform => (crate::connect_options(&cfg.database_url).await?, None),
            AuthorityClass::GuestSql => {
                let login = GuestLogin::resolve(&cfg.database_url).await?;
                (login.sqlx_options(), Some(login))
            }
        };
        let timeout = cfg.statement_timeout_ms.to_string();
        let size = u32::try_from(match class {
            AuthorityClass::GuestSql => cfg.guest_pool_max_size,
            AuthorityClass::Platform => cfg.platform_pool_max_size,
        })?;
        let (retiring, _) = tokio::sync::watch::channel(false);
        let drain_on_release = Arc::clone(&self.drain);
        let discard_idle = Arc::clone(&self.drain);
        let retire_on_release = retiring.clone();
        let released = guest.as_ref().map(|_| Arc::new(tokio::sync::Notify::new()));
        let notify_on_release = released.as_ref().map(Arc::clone);
        let sqlx = PgPoolOptions::new()
            .max_connections(size)
            .acquire_timeout(Duration::from_millis(cfg.wait_timeout_ms))
            .test_before_acquire(false)
            .after_release(move |_, _| {
                if let Some(released) = &notify_on_release {
                    released.notify_waiters();
                }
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
        let pool = match (guest, released) {
            (Some(login), Some(released)) => {
                let wait = Duration::from_millis(cfg.wait_timeout_ms);
                let budget = Arc::new(LoginBudget::new(sqlx, cfg.guest_pool_max_size, released));
                let statements = build_guest_pool(
                    login,
                    &budget,
                    GuestPoolSettings {
                        wait,
                        statement_timeout_ms: cfg.statement_timeout_ms,
                        ping_idle_time,
                        drain: Arc::clone(&self.drain),
                        retiring: retiring.subscribe(),
                    },
                )?;
                ProjectPools::Guest {
                    budget,
                    statements,
                    wait,
                }
            }
            _ => ProjectPools::Platform(sqlx),
        };
        Ok(ProjectPool {
            pool,
            retiring,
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
                tracing::warn!(
                    project = %project,
                    class = class.as_str(),
                    error = %e,
                    "wamn:postgres: credential resolution failed"
                );
                return Err(failure(CheckoutErrorType::CredentialResolution, Some(e)));
            }
        };
        // A guest credential never reaches SQLx's URL parser, which reads and logs a password file.
        let login = if class == AuthorityClass::GuestSql {
            GuestLogin::login_name(&cfg.database_url)
                .await
                .map_err(anyhow::Error::from)
        } else {
            crate::identity(&cfg.database_url)
                .await
                .map(|(login, _)| login)
        }
        .map_err(|error| failure(CheckoutErrorType::CredentialIdentity, Some(error)))?;
        let key = PoolKey::new(project, login);
        // One login keeps one client type: the guest path never receives a SQLx pool.
        let conflict = || {
            tracing::warn!(
                project = %project,
                class = class.as_str(),
                "wamn:postgres: login already serves another authority class"
            );
            failure(CheckoutErrorType::LoginConflict, None)
        };
        if let Some(pool) = self
            .pools
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
            .get(&key)
        {
            return if pool.pool.serves(class) {
                Ok(Arc::clone(pool))
            } else {
                Err(conflict())
            };
        }
        let pp = match self.build_pool(&cfg, class, POOL_PING_IDLE_TIME).await {
            Ok(pool) => Arc::new(pool),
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
        let pool = w.active.entry(key).or_insert(pp);
        if pool.pool.serves(class) {
            Ok(Arc::clone(pool))
        } else {
            Err(conflict())
        }
    }

    pub fn destroy(&self, obj: Object) {
        destroy_connection(obj);
    }

    async fn checkout(
        &self,
        class: AuthorityClass,
        project: &wamn_registry::ProjectId,
        project_env_key: Option<&wamn_registry::ProjectEnvKey>,
        guest_statement: bool,
    ) -> Result<(CheckedOut, Arc<ProjectPool>), CheckoutError> {
        async {
            let mut pp = self.ensure_pool(class, project, project_env_key).await?;
            let mut acquired = pp.acquire(guest_statement).await;
            if acquired.is_err() && *pp.retiring.borrow() {
                // Resolve again only after the stale acquisition has been cancelled.
                pp = self.ensure_pool(class, project, project_env_key).await?;
                acquired = pp.acquire(guest_statement).await;
            }
            let obj = acquired.map_err(|e| {
                tracing::warn!(
                    project = %project,
                    class = class.as_str(),
                    error = %e,
                    "wamn:postgres pool checkout failed"
                );
                CheckoutError::new(CheckoutErrorType::PoolAcquire, project, class, Some(e))
            })?;
            Ok((obj, pp))
        }
        .instrument(tracing::info_span!(
            "wamn.postgres.acquire",
            wamn.authority_class = class.as_str(),
        ))
        .await
    }

    async fn checkout_class(
        &self,
        class: AuthorityClass,
        project: &wamn_registry::ProjectId,
        project_env_key: Option<&wamn_registry::ProjectEnvKey>,
    ) -> Result<(Object, Arc<ProjectPool>), CheckoutError> {
        let (CheckedOut::Sqlx(connection), pool) = self
            .checkout(class, project, project_env_key, false)
            .await?
        else {
            unreachable!("SQLx checkout selected");
        };
        Ok((connection, pool))
    }

    /// Acquire a guest session for an application statement or write claim.
    pub async fn checkout_guest_sql(
        &self,
        project: &wamn_registry::ProjectId,
        project_env_key: &wamn_registry::ProjectEnvKey,
    ) -> Result<(GuestConnection, Arc<ProjectPool>), CheckoutError> {
        let (CheckedOut::Guest(connection), pool) = self
            .checkout(
                AuthorityClass::GuestSql,
                project,
                Some(project_env_key),
                true,
            )
            .await?
        else {
            unreachable!("guest statement checkout selected");
        };
        Ok((connection, pool))
    }

    /// Acquire an authorization read connection with the guest login.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{ClassCredentials, ProjectConfig, StaticCredentialProvider};

    /// A platform credential that names the guest login cannot share its pool.
    #[tokio::test]
    async fn a_login_keeps_the_client_type_of_its_first_pool() {
        let key: wamn_registry::ProjectEnvKey = "acme--dev--billing".parse().unwrap();
        let triple = key.triple();
        let database = wamn_registry::name::project_env_database_name(
            &triple.org,
            &triple.project,
            &triple.env,
            &"a1b2c3d4".parse().unwrap(),
        );
        let url = format!(
            "postgres://{}:pw@{}:5432/{database}",
            wamn_role::APP_LOGIN,
            wamn_registry::name::project_database_host(
                &database,
                &wamn_registry::name::env_key(&triple.org, &triple.env),
            )
        );
        let config = ProjectConfig {
            credentials: ClassCredentials::default()
                .with_class(AuthorityClass::GuestSql, url.as_str())
                .with_class(AuthorityClass::Platform, url.as_str()),
            guest_pool_max_size: 1,
            platform_pool_max_size: 1,
            wait_timeout_ms: 1,
            statement_timeout_ms: 1,
        };
        for (first, second) in [
            (AuthorityClass::Platform, AuthorityClass::GuestSql),
            (AuthorityClass::GuestSql, AuthorityClass::Platform),
        ] {
            let mut provider = StaticCredentialProvider::default();
            provider.insert(triple.project.clone(), config.clone());
            let postgres = WamnPostgres::with_provider(Arc::new(provider));
            postgres
                .ensure_pool(first, &triple.project, Some(&key))
                .await
                .expect("the first class builds its pool");
            let error = postgres
                .ensure_pool(second, &triple.project, Some(&key))
                .await
                .expect_err("the other class must not receive that pool");
            assert!(matches!(error.type_, CheckoutErrorType::LoginConflict));
        }
    }
}
