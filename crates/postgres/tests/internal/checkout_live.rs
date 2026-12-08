use std::time::Duration;

use anyhow::ensure;
use wamn_identity_protocol::AuthorityClass;
use wamn_test_infrastructure::containers::start_postgres;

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
