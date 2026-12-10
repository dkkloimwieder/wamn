use anyhow::{Context as _, ensure};
use chrono::{DateTime, Utc};
use futures_util::StreamExt as _;
use sqlx::SqlSafeStr as _;
use sqlx::migrate::{Migration, MigrationType, Migrator};
use tokio_postgres::types::Type;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::{GuestConnection, SessionIdentity, SqlError, transaction_identity_sql};
use wamn_test_infrastructure::{database, identity};

use crate::PgError;
use crate::operation_sql::transaction::{restore_connection, take_conn};
use crate::operation_sql::{CommitFailure, SqlValue, Transaction, begin_on_connection};
use crate::types::into_guest_error;

use crate::operation_sql::test_pool::{TIMEOUT_MS, TestGuestPool};

struct GuestPool {
    project: database::Project,
    pool: TestGuestPool,
    identity: SessionIdentity,
}

impl GuestPool {
    async fn new() -> anyhow::Result<Self> {
        let project = database::project().await?;
        let principal =
            identity::platform_principal_id(&mut project.admin().await?, "wamn:provisioning")
                .await?;
        let pool = TestGuestPool::new(&project)?;
        Ok(Self {
            project,
            pool,
            identity: SessionIdentity {
                user_id: Some(principal),
                app: Some("receiving".parse()?),
                ..SessionIdentity::default()
            },
        })
    }

    async fn begin(&self) -> anyhow::Result<Transaction> {
        self.begin_with(self.pool.acquire().await?, &self.identity)
            .await
    }

    async fn begin_on_backend(&self, expected_pid: i32) -> anyhow::Result<Transaction> {
        let mut connection = self.pool.acquire().await?;
        let pid: i32 = connection
            .connection()
            .client()
            .query_typed_one("SELECT pg_catalog.pg_backend_pid() AS pid", &[])
            .await?
            .try_get(0)?;
        ensure!(pid == expected_pid, "the pool did not reuse the connection");
        self.begin_with(connection, &self.identity).await
    }

    async fn begin_with(
        &self,
        connection: GuestConnection,
        identity: &SessionIdentity,
    ) -> anyhow::Result<Transaction> {
        let (transaction, _) =
            begin_on_connection(connection, identity, false, None, TIMEOUT_MS, None).await?;
        Ok(transaction)
    }

    async fn migrate(&self, scripts: &[&'static str]) -> anyhow::Result<()> {
        let login = self
            .project
            .login_url(WorkloadRoleFamily::Migration.login_name())?;
        let mut connection = wamn_postgres::connect(login.as_str()).await?;
        let migrations = scripts.iter().zip(1..).map(|(sql, version)| {
            Migration::new(
                version,
                "prepared statement test".into(),
                MigrationType::Simple,
                (*sql).into_sql_str(),
                false,
            )
        });
        let table = wamn_postgres::migrations::platform_history_table("prepared_statement_test");
        wamn_postgres::migrations::run(
            &mut connection,
            Migrator::with_migrations(migrations.collect()),
            table,
        )
        .await
        .map(drop)
    }
}

async fn guest_query(
    transaction: &Transaction,
    sql: &'static str,
    parameters: Vec<SqlValue>,
) -> anyhow::Result<Vec<Vec<SqlValue>>> {
    query_outcome(transaction, sql, parameters)
        .await?
        .map_err(|_| anyhow::anyhow!("guest query failed"))
}

async fn query_outcome(
    transaction: &Transaction,
    sql: &'static str,
    parameters: Vec<SqlValue>,
) -> anyhow::Result<Result<Vec<Vec<SqlValue>>, SqlError>> {
    let opened = transaction
        .query(
            InvocationExecution::default(),
            sql.to_owned(),
            parameters,
            tracing::Span::none(),
        )
        .await;
    let mut rows = match opened {
        Ok(rows) => rows,
        Err(error) => return Ok(Err(error)),
    };
    let mut result = Vec::new();
    while let Some(batch) = rows.batches.next().await {
        result.extend(batch);
    }
    Ok(rows.finished.await?.map(|()| result))
}

async fn commit(transaction: &Transaction) -> anyhow::Result<()> {
    transaction
        .commit(Some(InvocationExecution::default()))
        .await
        .map_err(|_| anyhow::anyhow!("guest transaction did not commit"))
}

const PARAMETERIZED_QUERY: &str = "SELECT $1::integer";

async fn run_parameterized_query(transaction: &Transaction) -> anyhow::Result<()> {
    guest_query(transaction, PARAMETERIZED_QUERY, vec![SqlValue::Int32(7)]).await?;
    Ok(())
}

async fn plan_stats(transaction: &Transaction) -> anyhow::Result<(i32, DateTime<Utc>, i64)> {
    let mut connection = take_conn(&transaction.state)?;
    let row = connection
        .connection()
        .client()
        .query_typed_one(
            "SELECT pg_backend_pid(), prepare_time, generic_plans
         FROM pg_catalog.pg_prepared_statements WHERE statement = $1 AND NOT from_sql",
            &[(&PARAMETERIZED_QUERY, Type::TEXT)],
        )
        .await
        .context("read the plan counters")?;
    let stats = (row.try_get(0)?, row.try_get(1)?, row.try_get(2)?);
    restore_connection(connection, &transaction.state);
    Ok(stats)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_transactions_reuse_prepared_and_generic_plans() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let first = guest.begin().await?;
    run_parameterized_query(&first).await?;
    let (backend, prepared_at, _) = plan_stats(&first).await?;
    commit(&first).await?;

    for run in 2..=7 {
        let transaction = guest.begin().await?;
        run_parameterized_query(&transaction).await?;
        let (current, prepare_time, generic_plans) = plan_stats(&transaction).await?;
        ensure!(current == backend, "the guest connection was replaced");
        ensure!(prepare_time == prepared_at, "the plan was prepared again");
        if run == 7 {
            ensure!(generic_plans > 0, "PostgreSQL did not use a generic plan");
        }
        transaction.rollback().await?;
    }
    Ok(())
}

async fn backend_pid(transaction: &Transaction) -> anyhow::Result<i32> {
    let rows = guest_query(
        transaction,
        "SELECT pg_catalog.pg_backend_pid()",
        Vec::new(),
    )
    .await?;
    let [row] = rows.as_slice() else {
        anyhow::bail!("the backend identifier query did not return one row");
    };
    let [SqlValue::Int32(pid)] = row.as_slice() else {
        anyhow::bail!("the backend identifier had the wrong type");
    };
    Ok(*pid)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_join_order_settings_reset_before_another_app_reuses_the_connection()
-> anyhow::Result<()> {
    const SETTINGS: &str = "SELECT pg_catalog.pg_backend_pid(),
        pg_catalog.current_setting('join_collapse_limit')::integer,
        pg_catalog.current_setting('from_collapse_limit')::integer,
        (SELECT reset_val::integer FROM pg_catalog.pg_settings WHERE name = 'join_collapse_limit'),
        (SELECT reset_val::integer FROM pg_catalog.pg_settings WHERE name = 'from_collapse_limit')";

    let settings = async |transaction: &Transaction| -> anyhow::Result<(i32, [i32; 2], [i32; 2])> {
        let rows = guest_query(transaction, SETTINGS, Vec::new()).await?;
        let [row] = rows.as_slice() else {
            anyhow::bail!("the settings query did not return one row");
        };
        let [
            SqlValue::Int32(pid),
            SqlValue::Int32(join),
            SqlValue::Int32(from),
            SqlValue::Int32(default_join),
            SqlValue::Int32(default_from),
        ] = row.as_slice()
        else {
            anyhow::bail!("the settings query returned unexpected types");
        };
        Ok((*pid, [*join, *from], [*default_join, *default_from]))
    };
    let guest = GuestPool::new().await?;
    let enabled = SessionIdentity {
        written_join_order: true,
        ..guest.identity.clone()
    };
    let disabled = SessionIdentity {
        app: Some("shipping".parse()?),
        ..guest.identity.clone()
    };

    for commits in [true, false] {
        let first = guest
            .begin_with(guest.pool.acquire().await?, &enabled)
            .await?;
        let (pid, limits, defaults) = settings(&first).await?;
        ensure!(
            defaults.iter().all(|&value| value != 1),
            "the server defaults must differ from the guest limits"
        );
        ensure!(
            limits == [1, 1],
            "the enabled guest did not get both limits"
        );
        if commits {
            commit(&first).await?;
        } else {
            first.rollback().await?;
        }

        let next = guest
            .begin_with(guest.pool.acquire().await?, &disabled)
            .await?;
        let (current_pid, limits, _) = settings(&next).await?;
        ensure!(current_pid == pid, "the pool did not reuse the connection");
        ensure!(
            limits == defaults,
            "the disabled guest did not get the server defaults"
        );
        commit(&next).await?;
    }
    Ok(())
}

async fn ensure_replaced(guest: &GuestPool, original: i32) -> anyhow::Result<()> {
    let next = guest.begin().await?;
    ensure!(
        backend_pid(&next).await? != original,
        "the pool reused the discarded connection"
    );
    next.wal_position()
        .await
        .map_err(|_| anyhow::anyhow!("host statement failed on the replacement connection"))?;
    commit(&next).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_commit_allows_later_statements_but_fails_host_commit() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let transaction = guest.begin().await?;
    let backend = backend_pid(&transaction).await?;
    guest_query(&transaction, "COMMIT", Vec::new()).await?;
    ensure!(
        backend_pid(&transaction).await? == backend,
        "the later statement did not run on the same connection"
    );

    let result = transaction
        .commit(Some(InvocationExecution::default()))
        .await;
    ensure!(
        matches!(result, Err(CommitFailure::Uncertain(_))),
        "the host commit did not report an uncertain outcome"
    );
    ensure_replaced(&guest, backend).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_commit_and_chain_fails_host_rollback() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let principal =
        identity::platform_principal_id(&mut guest.project.admin().await?, "wamn:executor").await?;
    let transaction = guest.begin().await?;
    let backend = backend_pid(&transaction).await?;
    guest_query(&transaction, "COMMIT AND CHAIN", Vec::new()).await?;
    let mut connection = take_conn(&transaction.state)?;
    connection
        .connection()
        .client()
        .batch_execute(&transaction_identity_sql(
            &principal,
            "",
            "receiving",
            None,
            None,
        ))
        .await?;
    restore_connection(connection, &transaction.state);
    let rows = guest_query(
        &transaction,
        "SELECT wamn_authority.current_principal_id() = $1::text::uuid",
        vec![SqlValue::Text(principal.to_string())],
    )
    .await?;
    ensure!(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Boolean(true)])),
        "the replacement transaction did not bind the caller"
    );

    ensure!(
        transaction.rollback().await.is_err(),
        "the host rollback accepted the replacement transaction"
    );
    ensure_replaced(&guest, backend).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_statement_error_allows_rollback_and_connection_reuse() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let transaction = guest.begin().await?;
    let backend = backend_pid(&transaction).await?;
    let rows = guest_query(
        &transaction,
        "SELECT pg_catalog.pg_try_advisory_lock(8)",
        Vec::new(),
    )
    .await?;
    ensure!(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Boolean(true)])),
        "the session did not acquire the advisory lock"
    );
    guest_query(&transaction, "SAVEPOINT before_error", Vec::new()).await?;
    let result = query_outcome(&transaction, "SELECT 1 / 0", Vec::new()).await?;
    ensure!(
        matches!(result, Err(SqlError::QueryError((code, _))) if code == "22012"),
        "PostgreSQL did not report division by zero"
    );
    let result = query_outcome(
        &transaction,
        "ROLLBACK TO SAVEPOINT before_error",
        Vec::new(),
    )
    .await?;
    ensure!(
        matches!(result, Err(SqlError::QueryError((code, _))) if code == "WAMN2"),
        "the guest statement did not receive the closed transaction error"
    );
    let result = transaction
        .commit(Some(InvocationExecution::default()))
        .await;
    ensure!(
        matches!(result, Err(CommitFailure::Uncertain(SqlError::QueryError((code, _)))) if code == "WAMN2"),
        "the host commit did not receive the closed transaction error"
    );

    transaction.rollback().await?;
    let next = guest.begin_on_backend(backend).await?;
    let rows = guest_query(
        &next,
        "SELECT NOT EXISTS (
            SELECT FROM pg_catalog.pg_locks
            WHERE pid = pg_catalog.pg_backend_pid() AND locktype = 'advisory'
         )",
        Vec::new(),
    )
    .await?;
    ensure!(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Boolean(true)])),
        "the reused session still holds the advisory lock"
    );
    commit(&next).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_sql_prepare_discards_connection_after_rollback() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let transaction = guest.begin().await?;
    let backend = backend_pid(&transaction).await?;
    guest_query(&transaction, "PREPARE guest_plan AS SELECT 1", Vec::new()).await?;
    transaction.rollback().await?;
    ensure_replaced(&guest, backend).await
}

async fn mark_host_plan(transaction: &Transaction) -> anyhow::Result<i32> {
    transaction
        .wal_position()
        .await
        .map_err(|_| anyhow::anyhow!("host statement failed"))?;
    let mut connection = take_conn(&transaction.state)?;
    // The WAL position statement is the only prepared statement on this new session.
    let backend = connection
        .connection()
        .client()
        .query_typed_one(
            "SELECT pg_backend_pid() FROM (
            SELECT set_config('wamn_test.host_plan', name, true)
            FROM pg_catalog.pg_prepared_statements WHERE NOT from_sql LIMIT 1
         ) AS prepared",
            &[],
        )
        .await?
        .try_get(0)?;
    restore_connection(connection, &transaction.state);
    Ok(backend)
}

const DEALLOCATE_HOST_PLAN: &str = "DO $$ BEGIN
    EXECUTE pg_catalog.format('DEALLOCATE %I', current_setting('wamn_test.host_plan'));
END $$";

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_deallocate_of_host_plan_discards_connection() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let transaction = guest.begin().await?;
    let backend = mark_host_plan(&transaction).await?;
    guest_query(&transaction, DEALLOCATE_HOST_PLAN, Vec::new()).await?;
    commit(&transaction).await?;
    ensure_replaced(&guest, backend).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn missing_host_plan_discards_connection_before_rollback() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let transaction = guest.begin().await?;
    let backend = mark_host_plan(&transaction).await?;
    guest_query(&transaction, DEALLOCATE_HOST_PLAN, Vec::new()).await?;
    ensure!(
        matches!(transaction.wal_position().await, Err(SqlError::QueryError((code, _))) if code == "26000"),
        "the removed host statement did not produce an invalid statement error"
    );
    transaction.rollback().await?;
    ensure_replaced(&guest, backend).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_can_never_return_a_replaced_host_plan_to_the_pool() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let transaction = guest.begin().await?;
    let backend = mark_host_plan(&transaction).await?;
    guest_query(
        &transaction,
        "DO $$ DECLARE plan_name text := current_setting('wamn_test.host_plan');
         BEGIN
             EXECUTE pg_catalog.format('DEALLOCATE %I', plan_name);
             EXECUTE pg_catalog.format('PREPARE %I AS SELECT 1', plan_name);
         END $$",
        Vec::new(),
    )
    .await?;
    commit(&transaction).await?;
    ensure_replaced(&guest, backend).await
}

const SELECT_VALUE: &str = "SELECT value FROM cache_example";

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_cache_is_separate_for_apps_on_one_connection() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    sqlx::raw_sql(
        "CREATE SCHEMA cache_first;
         CREATE SCHEMA cache_second;
         CREATE TABLE cache_first.cache_example (value integer);
         CREATE TABLE cache_second.cache_example (value text);
         INSERT INTO cache_first.cache_example VALUES (1);
         INSERT INTO cache_second.cache_example VALUES ('second');
         GRANT USAGE ON SCHEMA cache_first, cache_second TO wamn_app;
         GRANT SELECT ON cache_first.cache_example, cache_second.cache_example TO wamn_app;",
    )
    .execute(&mut guest.project.admin().await?)
    .await?;
    let mut first_identity = guest.identity.clone();
    first_identity.schema = Some("cache_first".to_owned());
    let first = guest
        .begin_with(guest.pool.acquire().await?, &first_identity)
        .await?;
    let backend = backend_pid(&first).await?;
    let rows = guest_query(&first, SELECT_VALUE, Vec::new()).await?;
    ensure!(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Int32(1)])),
        "the first application did not read its own record"
    );
    commit(&first).await?;

    let mut second_identity = guest.identity.clone();
    second_identity.app = Some("shipping".parse()?);
    second_identity.schema = Some("cache_second".to_owned());
    let second = guest
        .begin_with(guest.pool.acquire().await?, &second_identity)
        .await?;
    ensure!(
        backend_pid(&second).await? == backend,
        "the pool did not reuse the connection"
    );
    let rows = guest_query(&second, SELECT_VALUE, Vec::new()).await?;
    ensure!(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Text(value)] if value == "second")),
        "the second application did not read its own record"
    );
    commit(&second).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_cache_clears_on_an_app_switch_with_the_same_schema() -> anyhow::Result<()> {
    const QUERY: &str = "SELECT wamn_authority.current_app()";
    let cache_state = async |transaction: &Transaction| -> anyhow::Result<(i32, bool)> {
        let mut connection = take_conn(&transaction.state)?;
        let row = connection
            .connection()
            .client()
            .query_typed_one(
                "SELECT pg_catalog.pg_backend_pid(), EXISTS (
                 SELECT 1 FROM pg_catalog.pg_prepared_statements
                 WHERE statement = $1 AND NOT from_sql
             )",
                &[(&QUERY, Type::TEXT)],
            )
            .await
            .context("read the app statement cache")?;
        let state = (row.try_get(0)?, row.try_get(1)?);
        restore_connection(connection, &transaction.state);
        Ok(state)
    };

    let guest = GuestPool::new().await?;
    let first = guest.begin().await?;
    guest_query(&first, QUERY, Vec::new()).await?;
    let (backend, prepared) = cache_state(&first).await?;
    ensure!(prepared, "the first app did not cache its statement");
    commit(&first).await?;

    let second_identity = SessionIdentity {
        app: Some("shipping".parse()?),
        ..guest.identity.clone()
    };
    let second = guest
        .begin_with(guest.pool.acquire().await?, &second_identity)
        .await?;
    // The first statement sends the setup batch, which clears the cache.
    guest_query(&second, "SELECT 1", Vec::new()).await?;
    let (current, prepared) = cache_state(&second).await?;
    ensure!(current == backend, "the pool did not reuse the connection");
    ensure!(
        !prepared,
        "the first app's statement survived the app switch"
    );
    let rows = guest_query(&second, QUERY, Vec::new()).await?;
    ensure!(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Text(app)] if app == "shipping")),
        "the second app did not read its own identity"
    );
    commit(&second).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn first_call_after_a_column_type_change_fails_once_and_closes_the_connection()
-> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let create = "CREATE TABLE public.cache_example (value integer);
         INSERT INTO public.cache_example VALUES (42);
         GRANT SELECT ON public.cache_example TO wamn_app;";
    guest.migrate(&[create]).await?;
    let first = guest.begin().await?;
    let backend = backend_pid(&first).await?;
    guest_query(&first, SELECT_VALUE, Vec::new()).await?;
    commit(&first).await?;

    guest
        .migrate(&[
            create,
            "ALTER TABLE public.cache_example ALTER COLUMN value TYPE bigint",
        ])
        .await?;
    let stale = guest.begin_on_backend(backend).await?;
    let outcome = query_outcome(&stale, SELECT_VALUE, Vec::new())
        .await?
        .map_err(into_guest_error);
    ensure!(
        matches!(outcome, Err(PgError::QueryError((code, _))) if code == "0A000"),
        "the first call after the type change did not return SQLSTATE 0A000"
    );
    let next = guest.begin().await?;
    ensure!(
        backend_pid(&next).await? != backend,
        "the stale connection returned to the pool"
    );
    let rows = guest_query(&next, SELECT_VALUE, Vec::new()).await?;
    ensure!(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Int64(42)])),
        "the cached query did not return the record with its new type"
    );
    commit(&next).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn first_call_after_a_function_result_type_change_fails_once_and_closes_the_connection()
-> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let create = "CREATE FUNCTION public.cache_fn() RETURNS TABLE(value integer)
             LANGUAGE sql AS $$ SELECT 42 $$;
         GRANT EXECUTE ON FUNCTION public.cache_fn() TO wamn_app;";
    guest.migrate(&[create]).await?;
    let first = guest.begin().await?;
    let backend = backend_pid(&first).await?;
    let sql = "SELECT value FROM public.cache_fn()";
    guest_query(&first, sql, Vec::new()).await?;
    commit(&first).await?;

    guest
        .migrate(&[
            create,
            "DROP FUNCTION public.cache_fn();
         CREATE FUNCTION public.cache_fn() RETURNS TABLE(value bigint)
             LANGUAGE sql AS $$ SELECT 42::bigint $$;
         GRANT EXECUTE ON FUNCTION public.cache_fn() TO wamn_app;",
        ])
        .await?;
    let stale = guest.begin_on_backend(backend).await?;
    let outcome = query_outcome(&stale, sql, Vec::new())
        .await?
        .map_err(into_guest_error);
    ensure!(
        matches!(outcome, Err(PgError::QueryError((code, _))) if code == "0A000"),
        "the first call after the type change did not return SQLSTATE 0A000"
    );
    let next = guest.begin().await?;
    ensure!(
        backend_pid(&next).await? != backend,
        "the stale connection returned to the pool"
    );
    let rows = guest_query(&next, sql, Vec::new()).await?;
    ensure!(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Int64(42)])),
        "the cached function did not return its new type"
    );
    commit(&next).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_search_path_change_discards_a_connection_with_a_stale_plan() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    guest
        .migrate(&["CREATE SCHEMA cache_other;
         CREATE TABLE public.cache_example (value integer);
         CREATE TABLE cache_other.cache_example (value text);
         INSERT INTO public.cache_example VALUES (42);
         INSERT INTO cache_other.cache_example VALUES ('other');
         GRANT USAGE ON SCHEMA cache_other TO wamn_app;
         GRANT SELECT ON public.cache_example, cache_other.cache_example TO wamn_app;"])
        .await?;
    let first = guest.begin().await?;
    let backend = backend_pid(&first).await?;
    guest_query(&first, "SET LOCAL search_path = cache_other", Vec::new()).await?;
    let rows = guest_query(&first, SELECT_VALUE, Vec::new()).await?;
    ensure!(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Text(_)])),
        "the guest query did not use the local search path"
    );
    commit(&first).await?;

    let next = guest.begin().await?;
    ensure!(
        backend_pid(&next).await? == backend,
        "the pool did not reuse the connection"
    );
    let stale_plan = match query_outcome(&next, SELECT_VALUE, Vec::new()).await? {
        Ok(rows) => {
            ensure!(
                matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Int32(42)])),
                "the query returned a result from outside the bound search path"
            );
            commit(&next).await?;
            false
        }
        Err(SqlError::QueryError((code, _))) if code == "0A000" => true,
        Err(_) => anyhow::bail!("the guest query failed with an unexpected error"),
    };

    let after = guest.begin().await?;
    if stale_plan {
        ensure!(
            backend_pid(&after).await? != backend,
            "the pool reused a connection with a stale plan"
        );
    }
    let rows = guest_query(&after, SELECT_VALUE, Vec::new()).await?;
    ensure!(
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Int32(42)])),
        "the statement failed to return its result under the bound search path"
    );
    commit(&after).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn guest_commit_and_rollback_reset_session_state_before_reuse() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    sqlx::raw_sql(
        "DO $$ BEGIN
             EXECUTE pg_catalog.format('GRANT TEMPORARY ON DATABASE %I TO wamn_app', current_database());
         END $$",
    )
    .execute(&mut guest.project.admin().await?)
    .await?;
    for commits in [true, false] {
        let mut connection = guest.pool.acquire().await?;
        let initial_name: String = connection
            .connection()
            .client()
            .query_typed_one("SHOW application_name", &[])
            .await?
            .try_get(0)?;
        // Seed state that persists independently of commit or rollback.
        connection
            .connection()
            .client()
            .batch_execute(
                "SET application_name = 'guest_cache_test';
             SET statement_timeout = '0';
             SELECT pg_advisory_lock(8);
             CREATE TEMP TABLE cache_temp ();
             LISTEN cache_test;",
            )
            .await?;
        let transaction = guest.begin_with(connection, &guest.identity).await?;
        let backend = backend_pid(&transaction).await?;
        if commits {
            commit(&transaction).await?;
        } else {
            transaction.rollback().await?;
        }
        let mut connection = guest.pool.acquire().await?;
        let clean: bool = connection.connection().client().query_typed_one(
            "SELECT pg_backend_pid() = $1
                 AND current_setting('application_name') = $2
                 AND (SELECT setting::integer FROM pg_settings WHERE name = 'statement_timeout') = $3
                 AND NOT EXISTS (SELECT FROM pg_locks WHERE pid = pg_backend_pid() AND locktype = 'advisory')
                 AND to_regclass('pg_temp.cache_temp') IS NULL
                 AND NOT EXISTS (SELECT FROM pg_listening_channels())",
            &[(&backend, Type::INT4), (&initial_name, Type::TEXT), (&i32::try_from(TIMEOUT_MS)?, Type::INT4)],
        )
        .await?.try_get(0)?;
        connection.repool();
        ensure!(clean, "the reused session carried guest state");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn missing_argument_returns_the_server_refusal_and_keeps_the_connection() -> anyhow::Result<()>
{
    let guest = GuestPool::new().await?;
    let transaction = guest.begin().await?;
    let backend = backend_pid(&transaction).await?;
    let result = query_outcome(
        &transaction,
        "SELECT $1::integer, $2::integer",
        vec![SqlValue::Int32(1)],
    )
    .await?;
    ensure!(
        matches!(result, Err(SqlError::QueryError((code, _))) if code == "08P01"),
        "PostgreSQL did not refuse the Bind message"
    );
    transaction.rollback().await?;
    let next = guest.begin_on_backend(backend).await?;
    commit(&next).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn invalid_numeric_argument_returns_its_input_sqlstate() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let transaction = guest.begin().await?;
    let result = query_outcome(
        &transaction,
        "SELECT $1::integer, $2::numeric",
        vec![SqlValue::Int32(1), SqlValue::Numeric("0x10".into())],
    )
    .await?;
    ensure!(
        matches!(result, Err(SqlError::QueryError((code, _))) if code == "22P02"),
        "the invalid numeric argument did not return its input error"
    );
    transaction.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn copy_response_closes_the_connection() -> anyhow::Result<()> {
    let guest = GuestPool::new().await?;
    let transaction = guest.begin().await?;
    let backend = backend_pid(&transaction).await?;
    let result = query_outcome(&transaction, "COPY (SELECT 1) TO STDOUT", Vec::new()).await?;
    ensure!(
        matches!(result, Err(SqlError::ConnectionUnavailable)),
        "a COPY response did not end the connection"
    );
    transaction.rollback().await?;
    ensure_replaced(&guest, backend).await
}
