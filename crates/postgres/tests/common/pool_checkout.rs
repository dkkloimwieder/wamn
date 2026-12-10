use std::time::Duration;

use anyhow::{Context as _, ensure};
use sqlx::PgPool;
use wamn_identity_protocol::AuthorityClass;
use wamn_test_infrastructure::containers::Postgres;

use crate::{
    WamnPostgres,
    pool::{ResolvedCredential, StaticCredentialProvider},
};

pub(super) const STATEMENT_TIMEOUT_MS: u32 = 2345;

pub(super) async fn build_test_pool(
    postgres: &Postgres,
    class: AuthorityClass,
    ping_idle_time: Duration,
) -> anyhow::Result<PgPool> {
    let credential = ResolvedCredential {
        database_url: postgres.admin_url().to_owned(),
        guest_pool_max_size: 1,
        platform_pool_max_size: 1,
        wait_timeout_ms: 5000,
        statement_timeout_ms: STATEMENT_TIMEOUT_MS,
    };
    WamnPostgres::with_provider(std::sync::Arc::new(StaticCredentialProvider::default()))
        .build_pool(&credential, class, ping_idle_time)
        .await
        .map(|pool| match pool.pool {
            crate::pool::ProjectPools::Platform(pool) => pool,
            crate::pool::ProjectPools::Guest { budget, .. } => budget.reads.clone(),
        })
}

pub(super) async fn terminate_idle_backend(
    postgres: &Postgres,
    pool: &PgPool,
) -> anyhow::Result<i32> {
    let mut observer = crate::connect(postgres.admin_url()).await?;
    let mut connection = pool.acquire().await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *connection)
        .await?;
    drop(connection);

    tokio::time::timeout(Duration::from_secs(5), async {
        while pool.num_idle() == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .context("wait for the returned connection to become idle")?;

    let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, $2)")
        .bind(pid)
        .bind(5000_i64)
        .fetch_one(&mut observer)
        .await?;
    ensure!(terminated, "the idle backend must exit before checkout");
    Ok(pid)
}
