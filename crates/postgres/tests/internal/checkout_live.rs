use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use sqlx::PgConnection;
use wamn_identity_protocol::AuthorityClass;
use wamn_test_infrastructure::containers::{relay, start_postgres};
use wamn_test_infrastructure::database;

use crate::WamnPostgres;
use crate::pool::{CredentialProvider, Object, ResolvedCredential};

#[path = "../common/pool_checkout.rs"]
mod pool_checkout;

use pool_checkout::{STATEMENT_TIMEOUT_MS, build_test_pool, terminate_idle_backend};

#[tokio::test]
#[ignore = "requires: docker"]
async fn one_acquire_recovers_when_both_idle_connections_stop_replying() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let mut url = url::Url::parse(postgres.admin_url())?;
    let online = relay(&mut url).await;
    let pool = crate::pool(url.as_str(), 2).await?;
    let mut first = pool.acquire().await?;
    let mut second = pool.acquire().await?;
    first.return_to_pool().await;
    second.return_to_pool().await;
    assert_eq!(pool.num_idle(), 2);

    online.send(false)?;
    online.send(true)?;
    // The ping limit is one second. The acquire timeout is five.
    let mut connection = tokio::time::timeout(Duration::from_secs(3), pool.acquire()).await??;
    let answer: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&mut *connection)
        .await?;
    assert_eq!(answer, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn checkout_within_idle_time_returns_dead_connection() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let pool =
        build_test_pool(&postgres, AuthorityClass::Platform, Duration::from_hours(1)).await?;
    terminate_idle_backend(&postgres, &pool).await?;

    let mut connection = pool.acquire().await?;
    let error = sqlx::raw_sql("SELECT 1")
        .execute(&mut *connection)
        .await
        .expect_err("the first statement on the terminated connection must fail");
    let terminated = error
        .as_database_error()
        .is_some_and(|error| error.code().as_deref() == Some("57P01"));
    ensure!(
        crate::connection_lost(&error) || terminated,
        "the first statement must fail because the connection was lost"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn checkout_past_idle_time_replaces_dead_connection() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let pool = build_test_pool(&postgres, AuthorityClass::GuestSql, Duration::ZERO).await?;
    let terminated_pid = terminate_idle_backend(&postgres, &pool).await?;

    let mut connection = pool.acquire().await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *connection)
        .await?;
    ensure!(pid != terminated_pid, "checkout must open a new connection");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn checkout_sets_statement_timeout_on_new_connection() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let pool = build_test_pool(&postgres, AuthorityClass::Platform, Duration::ZERO).await?;
    let mut connection = pool.acquire().await?;

    let timeout_ms: i64 = sqlx::query_scalar(
        "SELECT setting::bigint FROM pg_settings WHERE name = 'statement_timeout'",
    )
    .fetch_one(&mut *connection)
    .await?;
    ensure!(
        timeout_ms == i64::from(STATEMENT_TIMEOUT_MS),
        "the new connection must use the configured statement timeout"
    );
    Ok(())
}

/// Use the private container's address for both classes, with their real logins.
struct ContainerCredentials {
    guest: String,
    platform: RwLock<String>,
}

#[async_trait::async_trait]
impl CredentialProvider for ContainerCredentials {
    async fn resolve(
        &self,
        _: &wamn_registry::ProjectId,
        class: AuthorityClass,
        _: Option<&wamn_registry::ProjectEnvKey>,
    ) -> anyhow::Result<Option<ResolvedCredential>> {
        let url = match class {
            AuthorityClass::GuestSql => self.guest.clone(),
            AuthorityClass::Platform => self.platform.read().expect("test credential").clone(),
        };
        Ok(Some(ResolvedCredential {
            database_url: url,
            guest_pool_max_size: 2,
            platform_pool_max_size: 2,
            wait_timeout_ms: 5_000,
            statement_timeout_ms: STATEMENT_TIMEOUT_MS,
        }))
    }
}

async fn backend_pid(connection: &mut PgConnection) -> anyhow::Result<i32> {
    Ok(sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(connection)
        .await?)
}

async fn gone(observer: &mut PgConnection, pids: &[i32]) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE pid = ANY($1)")
                    .bind(pids)
                    .fetch_one(&mut *observer)
                    .await?;
            if count == 0 {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("wait for PostgreSQL backends to close")?
}

async fn returned_to_pool(pool: &crate::pool::ProjectPool) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        while pool.pool.num_idle() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("wait for a connection to return to its pool")
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn draining_closes_idle_and_returned_connections_for_every_project_and_login()
-> anyhow::Result<()> {
    let project = database::project().await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let pools = Arc::new(WamnPostgres::with_provider(Arc::new(
        ContainerCredentials {
            guest: project.login_url(wamn_role::APP_LOGIN)?.into(),
            platform: RwLock::new(project.login_url(wamn_role::PLATFORM_LOGIN)?.into()),
        },
    )));
    let projects = ["billing".parse()?, "reports".parse()?];
    let mut held = Vec::<(Object, i32)>::new();
    let mut idle_pids = Vec::new();
    for project in &projects {
        for class in AuthorityClass::ALL {
            let (mut active, pool) = pools.checkout_class(class, project, None).await?;
            let (mut idle, _) = pools.checkout_class(class, project, None).await?;
            let active_pid = backend_pid(&mut active).await?;
            held.push((active, active_pid));
            idle_pids.push(backend_pid(&mut idle).await?);
            drop(idle);
            returned_to_pool(&pool).await?;
        }
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let (finish, finished) = tokio::sync::oneshot::channel();
    let drain = tokio::spawn({
        let pools = Arc::clone(&pools);
        async move { pools.drain_until(deadline, finished).await }
    });
    gone(&mut observer, &idle_pids).await?;

    let (mut returned_after_scan, last_pid) = held.pop().context("one held backend remains")?;
    let mut used_pids = Vec::new();
    for (mut connection, pid) in held {
        ensure!(
            backend_pid(&mut connection).await? == pid,
            "the checked-out backend must remain usable during drain"
        );
        used_pids.push(pid);
    }
    for project in [&projects[0], &"new-project".parse()?] {
        for class in AuthorityClass::ALL {
            let (mut connection, _) = pools.checkout_class(class, project, None).await?;
            used_pids.push(backend_pid(&mut connection).await?);
        }
    }
    gone(&mut observer, &used_pids).await?;
    finish.send(()).expect("pool drain is still active");
    drain.await??;
    ensure!(
        backend_pid(&mut returned_after_scan).await? == last_pid,
        "the held backend must survive the end of the scan"
    );
    drop(returned_after_scan);
    gone(&mut observer, &[last_pid]).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn retiring_project_pools_close_idle_backends_before_checked_out_backends()
-> anyhow::Result<()> {
    let database = database::project().await?;
    let mut observer = database::observer(&database.postgres, &database.database).await?;
    let pools = WamnPostgres::with_provider(Arc::new(ContainerCredentials {
        guest: database.login_url(wamn_role::APP_LOGIN)?.into(),
        platform: RwLock::new(database.login_url(wamn_role::PLATFORM_LOGIN)?.into()),
    }));
    let project = "reports".parse()?;
    let (mut active, _) = pools
        .checkout_class(AuthorityClass::GuestSql, &project, None)
        .await?;
    let active_pid = backend_pid(&mut active).await?;
    let mut idle_pids = Vec::new();
    for class in AuthorityClass::ALL {
        let (mut idle, pool) = pools.checkout_class(class, &project, None).await?;
        idle_pids.push(backend_pid(&mut idle).await?);
        drop(idle);
        returned_to_pool(&pool).await?;
    }

    let retirements = pools.retire_project_pools(&project);
    gone(&mut observer, &idle_pids).await?;
    ensure!(
        backend_pid(&mut active).await? == active_pid,
        "retirement must leave a checked-out backend usable"
    );

    drop(active);
    tokio::time::timeout(Duration::from_secs(5), async {
        for retirement in retirements {
            retirement.await?;
        }
        anyhow::Ok(())
    })
    .await
    .context("wait for both pools to retire")??;
    gone(&mut observer, &[active_pid]).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn queued_checkout_retries_with_the_replacement_credential() -> anyhow::Result<()> {
    let database = database::project().await?;
    let mut observer = database::observer(&database.postgres, &database.database).await?;
    let credentials = Arc::new(ContainerCredentials {
        guest: database.login_url(wamn_role::APP_LOGIN)?.into(),
        platform: RwLock::new(database.login_url(wamn_role::PLATFORM_LOGIN)?.into()),
    });
    let pools = WamnPostgres::with_provider(Arc::clone(&credentials) as Arc<_>);
    let project = "billing".parse()?;
    let (first, _) = pools.checkout_platform(&project).await?;
    let (second, _) = pools.checkout_platform(&project).await?;
    let mut queued = std::pin::pin!(pools.checkout_platform(&project));
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(queued.as_mut().poll(cx).is_pending()))
            .await
    );

    // Keep the old pool busy until the queued checkout has used the new login.
    *credentials.platform.write().expect("test credential") =
        database.login_url(wamn_role::APP_LOGIN)?.into();
    let retirements = pools.retire_project_pools(&project);
    let (mut connection, _) = queued.await?;
    let using_replacement: bool =
        sqlx::query_scalar("SELECT usename = $1 FROM pg_stat_activity WHERE pid = $2")
            .bind(wamn_role::APP_LOGIN)
            .bind(backend_pid(&mut connection).await?)
            .fetch_one(&mut observer)
            .await?;
    ensure!(
        using_replacement,
        "the queued checkout must use the replacement login"
    );

    drop((first, second));
    for retirement in retirements {
        retirement.await?;
    }
    Ok(())
}

/// Keeps the fields of each log that this crate writes.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<BTreeMap<&'static str, String>>>>);

struct Fields(BTreeMap<&'static str, String>);

impl tracing::field::Visit for Fields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name(), value.into());
    }
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name(), format!("{value:?}"));
    }
}

impl tracing::Subscriber for Logs {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_event() && metadata.target().starts_with("wamn_postgres")
    }
    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields(BTreeMap::new());
        event.record(&mut fields);
        self.0.lock().expect("test logs").push(fields.0);
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn a_refused_login_logs_its_sqlstate_without_the_server_text() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let mut login = url::Url::parse(postgres.admin_url())?;
    // The message of the server names the login.
    login
        .set_username("absent_login")
        .map_err(|()| anyhow::anyhow!("invalid login URL"))?;
    let pools = WamnPostgres::with_provider(Arc::new(ContainerCredentials {
        guest: login.clone().into(),
        platform: RwLock::new(login.into()),
    }));
    let logs = Logs::default();
    // With one dispatcher, tracing-core caches the interest of the thread that
    // logs first. Keep a second dispatcher alive so that a test on another
    // thread cannot disable the warning for this subscriber.
    let _other = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let subscriber = tracing::subscriber::set_default(logs.clone());
    let refused = pools.checkout_platform(&"billing".parse()?).await;
    drop(subscriber);
    ensure!(refused.is_err(), "the server must refuse the login");

    let logs = logs.0.lock().expect("test logs");
    let [log] = logs.as_slice() else {
        anyhow::bail!("a refused checkout must write one log: {logs:?}");
    };
    assert_eq!(log.get("sqlstate").map(String::as_str), Some("28P01"));
    assert!(!log.contains_key("error_type"));
    assert!(!log.values().any(|value| value.contains("absent_login")));
    Ok(())
}
