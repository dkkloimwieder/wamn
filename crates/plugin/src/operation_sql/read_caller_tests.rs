use anyhow::ensure;
use futures_util::StreamExt as _;
use sqlx::postgres::PgPoolOptions;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::{ConnectionGuard, GuestStatementCache, SessionIdentity};
use wamn_test_infrastructure::{database, identity};

use super::{SqlValue, Transaction, begin_on_connection};

async fn rows(
    transaction: &Transaction,
    sql: &str,
    parameters: Vec<SqlValue>,
) -> anyhow::Result<Vec<Vec<SqlValue>>> {
    let mut rows = transaction
        .query(
            InvocationExecution::default(),
            sql.to_owned(),
            parameters,
            tracing::Span::none(),
        )
        .await?;
    let mut result = Vec::new();
    while let Some(batch) = rows.batches.next().await {
        result.extend(batch);
    }
    rows.finished.await??;
    Ok(result)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_read_by_id_takes_no_transaction_id_and_writes_no_row() -> anyhow::Result<()> {
    let project = database::project().await?;
    let mut admin = project.admin().await?;
    let principal = identity::platform_principal_id(&mut admin, "wamn:executor").await?;
    sqlx::raw_sql(
        "CREATE TABLE public.read_caller_example (id integer PRIMARY KEY);
         INSERT INTO public.read_caller_example VALUES (1);
         GRANT SELECT ON public.read_caller_example TO wamn_app;",
    )
    .execute(&mut admin)
    .await?;
    let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(wamn_postgres::connect_options(login.as_str()).await?)
        .await?;
    let identity = SessionIdentity {
        user_id: Some(principal),
        app: Some("receiving".parse()?),
        ..SessionIdentity::default()
    };
    let (read, _) = begin_on_connection(
        ConnectionGuard::new(pool.acquire().await?),
        &identity,
        true,
        None,
        5000,
        &GuestStatementCache::new(1),
        None,
    )
    .await?;

    let found = rows(
        &read,
        "SELECT id FROM public.read_caller_example WHERE id = $1",
        vec![SqlValue::Int32(1)],
    )
    .await?;
    ensure!(
        matches!(found.as_slice(), [row] if matches!(row.as_slice(), [SqlValue::Int32(1)])),
        "the read by id did not return its row"
    );
    let state = rows(
        &read,
        "SELECT pg_catalog.pg_current_xact_id_if_assigned() IS NULL,
                (SELECT COALESCE(sum(n_tup_ins + n_tup_upd + n_tup_del), 0)
                   FROM pg_catalog.pg_stat_xact_all_tables)::integer,
                wamn_authority.current_principal_id() = $1::text::uuid",
        vec![SqlValue::Text(principal.to_string())],
    )
    .await?;
    ensure!(
        matches!(state.as_slice(), [row] if matches!(row.as_slice(),
            [SqlValue::Boolean(true), SqlValue::Int32(0), SqlValue::Boolean(true)])),
        "the read took a transaction id, wrote a row, or had no caller: {state:?}"
    );
    read.commit(Some(InvocationExecution::default()))
        .await
        .map_err(|_| anyhow::anyhow!("the read transaction did not commit"))
}
