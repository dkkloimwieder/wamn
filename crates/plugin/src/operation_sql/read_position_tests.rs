use std::time::Duration;

use anyhow::{Context as _, ensure};
use futures_util::StreamExt as _;
use sqlx::{Connection as _, postgres::PgPoolOptions};
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::{ConnectionGuard, GuestStatementCache, SessionIdentity};
use wamn_test_infrastructure::{database, identity};

use super::begin_on_connection;

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn read_position_precedes_the_snapshot() -> anyhow::Result<()> {
    let project = database::project().await?;
    let mut writer = project.admin().await?;
    let principal = identity::platform_principal_id(&mut writer, "wamn:provisioning").await?;
    // Pause the lookup after the built-in function returns on this disposable database.
    sqlx::raw_sql(
        "CREATE TABLE public.read_position_example (id integer PRIMARY KEY);
         GRANT SELECT ON public.read_position_example TO wamn_app;
         ALTER FUNCTION pg_catalog.pg_current_wal_lsn() RENAME TO wamn_test_original_wal_lsn;
         CREATE FUNCTION pg_catalog.pg_current_wal_lsn() RETURNS pg_catalog.pg_lsn
         LANGUAGE plpgsql VOLATILE AS $function$
         DECLARE
             saved_lsn pg_catalog.pg_lsn := pg_catalog.wamn_test_original_wal_lsn();
         BEGIN
             PERFORM pg_catalog.pg_advisory_xact_lock(1);
             RETURN saved_lsn;
         END;
         $function$;
         GRANT EXECUTE ON FUNCTION pg_catalog.pg_current_wal_lsn() TO wamn_app;",
    )
    .execute(&mut writer)
    .await?;

    let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(wamn_postgres::connect_options(login.as_str()).await?)
        .await?;
    let mut connection = pool.acquire().await?;
    let reader_pid: i32 = sqlx::query_scalar("SELECT pg_catalog.pg_backend_pid()")
        .persistent(false)
        .fetch_one(&mut *connection)
        .await?;
    let identity = SessionIdentity {
        user_id: Some(principal),
        app: Some("receiving".parse()?),
        ..SessionIdentity::default()
    };
    let statements = GuestStatementCache::new(1);

    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let mut blocker = project.admin().await?;
    let mut lock = blocker.begin().await?;
    sqlx::raw_sql("SELECT pg_catalog.pg_advisory_xact_lock(1)")
        .execute(&mut *lock)
        .await?;

    let ((read, _), before_write) = tokio::try_join!(
        async {
            anyhow::Ok(
                begin_on_connection(
                    ConnectionGuard::new(connection),
                    &identity,
                    true,
                    None,
                    5000,
                    &statements,
                    None,
                )
                .await?,
            )
        },
        async {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT FROM pg_catalog.pg_locks
                     WHERE pid = $1 AND locktype = 'advisory' AND NOT granted)",
                )
                .bind(reader_pid)
                .fetch_one(&mut observer)
                .await?
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                anyhow::Ok(())
            })
            .await
            .context("the WAL lookup did not wait on its advisory lock")??;

            let before_write: String =
                sqlx::query_scalar("SELECT pg_catalog.wamn_test_original_wal_lsn()::text")
                    .fetch_one(&mut observer)
                    .await?;
            sqlx::raw_sql("INSERT INTO public.read_position_example VALUES (1)")
                .execute(&mut writer)
                .await?;
            lock.rollback().await?;
            anyhow::Ok(before_write)
        }
    )?;

    // A read using READ COMMITTED would miss the row after this deletion.
    let mut deletion = writer.begin().await?;
    sqlx::raw_sql("DELETE FROM public.read_position_example WHERE id = 1")
        .execute(&mut *deletion)
        .await?;
    deletion.commit().await?;

    let rows = read
        .query(
            InvocationExecution::default(),
            "SELECT id FROM public.read_position_example WHERE id = 1".into(),
            Vec::new(),
            tracing::Span::none(),
        )
        .await?;
    let visible = rows
        .batches
        .fold(false, |_, _| std::future::ready(true))
        .await;
    rows.finished.await??;
    ensure!(
        visible,
        "the operation snapshot did not retain the writer's row"
    );

    let position = read.wal_position().await?;
    let precedes_write: bool = sqlx::query_scalar("SELECT $1::text::pg_lsn <= $2::text::pg_lsn")
        .bind(position)
        .bind(before_write)
        .fetch_one(&mut observer)
        .await?;
    ensure!(
        precedes_write,
        "the saved position followed the start of the write"
    );
    read.commit(Some(InvocationExecution::default()))
        .await
        .map_err(|_| anyhow::anyhow!("the read transaction did not commit"))
}
