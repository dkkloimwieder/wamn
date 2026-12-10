use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use sqlx::PgConnection;
use wamn_identity_protocol::AuthorityClass;
use wamn_test_infrastructure::containers::start_postgres;
use wamn_test_infrastructure::database;

use crate::WamnPostgres;
use crate::pool::{CredentialProvider, Object, ResolvedCredential};

#[path = "../common/pool_checkout.rs"]
mod pool_checkout;

use pool_checkout::{STATEMENT_TIMEOUT_MS, build_test_pool, terminate_idle_backend};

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
