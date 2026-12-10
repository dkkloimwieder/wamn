use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use futures_util::StreamExt as _;
use tracing_subscriber::layer::SubscriberExt as _;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_identity_protocol::AuthorityClass;
use wamn_package::canonical_name::CanonicalName;
use wamn_postgres::{SessionIdentity, SqlError, prepare_identity};
use wamn_test_infrastructure::database::{self, Project};
use wamn_test_infrastructure::identity;

use super::test_pool::{TIMEOUT_MS, TestGuestPool};
use super::transaction::Setup;
use super::{Claim, ClaimRequest, ClaimSend, SqlValue, Transaction, begin_on_connection};

async fn guest(project: &Project) -> anyhow::Result<(TestGuestPool, SessionIdentity)> {
    let principal =
        identity::platform_principal_id(&mut project.admin().await?, "wamn:provisioning").await?;
    let identity = SessionIdentity {
        user_id: Some(principal),
        app: Some("receiving".parse()?),
        ..SessionIdentity::default()
    };
    Ok((TestGuestPool::new(project)?, identity))
}

async fn admin_sql(project: &Project, sql: &'static str) -> anyhow::Result<()> {
    sqlx::raw_sql(sql)
        .execute(&mut project.admin().await?)
        .await?;
    Ok(())
}

async fn row_count(project: &Project, sql: &'static str) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(sql)
        .fetch_one(&mut project.admin().await?)
        .await?)
}

async fn query(
    transaction: &Transaction,
    sql: &str,
    parameters: Vec<SqlValue>,
    statement_span: tracing::Span,
) -> anyhow::Result<Result<Vec<Vec<SqlValue>>, SqlError>> {
    let mut rows = match transaction
        .query(
            InvocationExecution::default(),
            sql.to_owned(),
            parameters,
            statement_span,
        )
        .await
    {
        Ok(rows) => rows,
        Err(error) => return Ok(Err(error)),
    };
    let mut result = Vec::new();
    while let Some(batch) = rows.batches.next().await {
        result.extend(batch);
    }
    Ok(rows.finished.await?.map(|()| result))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_failed_setup_batch_returns_its_error_and_the_statement_changes_nothing()
-> anyhow::Result<()> {
    let project = database::project().await?;
    let (pool, identity) = guest(&project).await?;
    // The caller insert of the setup batch fails after its BEGIN.
    admin_sql(
        &project,
        "CREATE TABLE public.setup_example (id integer);
         GRANT INSERT, SELECT ON public.setup_example TO wamn_app;
         REVOKE INSERT ON platform.tx_identity FROM wamn_app;",
    )
    .await?;
    let (transaction, _) = begin_on_connection(
        pool.acquire().await?,
        &identity,
        false,
        None,
        TIMEOUT_MS,
        None,
    )
    .await?;
    let outcome = query(
        &transaction,
        "INSERT INTO public.setup_example VALUES (1) RETURNING id",
        Vec::new(),
        tracing::Span::none(),
    )
    .await?;
    ensure!(
        matches!(outcome, Err(SqlError::PermissionDenied)),
        "the statement did not return the error of its setup batch"
    );
    transaction.rollback().await?;
    ensure!(
        row_count(&project, "SELECT count(*) FROM public.setup_example").await? == 0,
        "the statement behind the failed setup batch changed the table"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_statement_sent_when_begin_did_not_run_is_refused_by_the_row_rules() -> anyhow::Result<()>
{
    let project = database::project().await?;
    let (pool, identity) = guest(&project).await?;
    admin_sql(
        &project,
        "CREATE TABLE public.stamped_example (
             id integer PRIMARY KEY,
             created_at timestamptz, created_by uuid,
             updated_at timestamptz, updated_by uuid);
         CREATE TRIGGER stamp BEFORE INSERT OR UPDATE ON public.stamped_example
             FOR EACH ROW EXECUTE FUNCTION
             wamn_history.stamp_row('created_at','created_by','updated_at','updated_by');
         GRANT INSERT, SELECT ON public.stamped_example TO wamn_app;",
    )
    .await?;
    // PostgreSQL parses a whole simple query before it runs any part of it,
    // so a syntax error keeps BEGIN and the caller insert from running.
    let mut bound = prepare_identity(
        AuthorityClass::GuestSql,
        false,
        &(&identity).into(),
        TIMEOUT_MS,
    )?;
    bound.append_statement(sqlx::AssertSqlSafe("SELECT ("));
    let mut connection = pool.acquire().await?;
    let begin = bound.hold_guest(connection.connection(), &identity, None);
    let transaction = Transaction::new(connection, Setup::Held(begin), TIMEOUT_MS, false);
    let outcome = query(
        &transaction,
        "INSERT INTO public.stamped_example (id) VALUES (1)",
        Vec::new(),
        tracing::Span::none(),
    )
    .await?;
    ensure!(
        matches!(&outcome, Err(SqlError::QueryError((code, _))) if code == "42601"),
        "the statement did not return the error of its setup batch"
    );
    transaction.rollback().await?;
    ensure!(
        row_count(&project, "SELECT count(*) FROM public.stamped_example").await? == 0,
        "a statement with no caller row wrote a row"
    );
    Ok(())
}

/// Count the spans that close.
struct ClosedSpans(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ClosedSpans {
    fn on_close(&self, _id: tracing::Id, _context: tracing_subscriber::layer::Context<'_, S>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

const READ_BY_ID: &str =
    "SELECT value, pg_catalog.pg_backend_pid() FROM public.read_by_id_example WHERE id = $1";

async fn read_by_id(transaction: &Transaction, span: tracing::Span) -> anyhow::Result<i32> {
    let rows = query(transaction, READ_BY_ID, vec![SqlValue::Int32(1)], span)
        .await?
        .map_err(|_| anyhow::anyhow!("the read by id failed"))?;
    let [row] = rows.as_slice() else {
        anyhow::bail!("the read by id did not return one row");
    };
    let [SqlValue::Text(value), SqlValue::Int32(pid)] = row.as_slice() else {
        anyhow::bail!("the read by id returned unexpected types");
    };
    ensure!(value == "one", "the read by id returned another row");
    Ok(*pid)
}

/// Every wait of a guest transaction on the database has its own span, and
/// the first statement carries the setup batch. A read by id that waits once
/// closes one span, its statement span, before it finishes.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_read_by_id_waits_for_one_trip() -> anyhow::Result<()> {
    let project = database::project().await?;
    let (pool, identity) = guest(&project).await?;
    admin_sql(
        &project,
        "CREATE TABLE public.read_by_id_example (id integer PRIMARY KEY, value text);
         INSERT INTO public.read_by_id_example VALUES (1, 'one');
         GRANT SELECT ON public.read_by_id_example TO wamn_app;",
    )
    .await?;
    // The first read prepares the statement on the one pooled connection.
    let (warm, _) = begin_on_connection(
        pool.acquire().await?,
        &identity,
        true,
        None,
        TIMEOUT_MS,
        None,
    )
    .await?;
    read_by_id(&warm, tracing::Span::none()).await?;
    warm.finish_read(Some(InvocationExecution::default()))
        .await
        .map_err(|_| anyhow::anyhow!("the first read did not finish"))?;
    let connection = pool.acquire().await?;

    let closed = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(ClosedSpans(Arc::clone(&closed)));
    let trace = tracing::subscriber::set_default(subscriber);
    let (read, _) =
        begin_on_connection(connection, &identity, true, None, TIMEOUT_MS, None).await?;
    let backend = read_by_id(&read, tracing::info_span!("wamn.postgres")).await?;
    read.finish_read(Some(InvocationExecution::default()))
        .await
        .map_err(|_| anyhow::anyhow!("the read did not finish"))?;
    let trips = closed.load(Ordering::Relaxed);
    drop(trace);
    ensure!(trips == 1, "the read by id waited for {trips} trips");

    // The connection returns to the pool after the commit and reset answer.
    let mut connection = pool.acquire().await?;
    let pid: i32 = connection
        .connection()
        .client()
        .query_typed_one("SELECT pg_catalog.pg_backend_pid()", &[])
        .await?
        .try_get(0)?;
    ensure!(
        pid == backend,
        "the finished read did not return its connection"
    );
    connection.repool();
    Ok(())
}

const CLAIMED_TABLE: &str = "CREATE TABLE public.claim_example (id integer PRIMARY KEY);
     GRANT INSERT, SELECT ON public.claim_example TO wamn_app;";

const CLAIMED_INSERT: &str = "INSERT INTO public.claim_example VALUES ($1)";

const CLAIMED_COUNT: &str = "SELECT count(*)::integer FROM public.claim_example";

const CLAIM_KEY: &str = "key-1";

fn claim_operation() -> anyhow::Result<CanonicalName> {
    Ok("receiving:orders/place@1.0.0".parse()?)
}

fn claim_request(operation: &CanonicalName) -> ClaimRequest<'_> {
    ClaimRequest {
        operation,
        key: CLAIM_KEY,
        bytes: b"request",
    }
}

/// Begin a write that holds its claim, and send its first statement.
async fn held_write(
    pool: &TestGuestPool,
    identity: &SessionIdentity,
    request: &ClaimRequest<'_>,
    id: i32,
) -> anyhow::Result<(Transaction, Result<Vec<Vec<SqlValue>>, SqlError>)> {
    let (transaction, _) = begin_on_connection(
        pool.acquire().await?,
        identity,
        false,
        None,
        TIMEOUT_MS,
        Some(ClaimSend::WithFirstStatement(request)),
    )
    .await?;
    let outcome = query(
        &transaction,
        CLAIMED_INSERT,
        vec![SqlValue::Int32(id)],
        tracing::Span::none(),
    )
    .await?;
    Ok((transaction, outcome))
}

async fn commit_with_result(
    transaction: &Transaction,
    request: &ClaimRequest<'_>,
    result: &str,
) -> anyhow::Result<()> {
    transaction.stage_finish(request.operation, request.key, result.to_owned());
    transaction
        .commit(Some(InvocationExecution::default()))
        .await
        .map_err(|_| anyhow::anyhow!("the claimed write did not commit"))
}

/// The claim that a repeated request finds when it claims again at begin.
async fn claim_again(
    pool: &TestGuestPool,
    identity: &SessionIdentity,
    request: &ClaimRequest<'_>,
) -> anyhow::Result<Claim> {
    let (transaction, claimed) = begin_on_connection(
        pool.acquire().await?,
        identity,
        false,
        None,
        TIMEOUT_MS,
        Some(ClaimSend::AtBegin(request, &mut false)),
    )
    .await?;
    ensure!(!claimed, "a repeated key was claimed again");
    let claim = transaction.read_claim(request).await?;
    transaction.rollback().await?;
    Ok(claim)
}

async fn claimed_ids(project: &Project) -> anyhow::Result<Vec<i32>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM public.claim_example ORDER BY id")
            .fetch_all(&mut project.admin().await?)
            .await?,
    )
}

async fn stored_result(project: &Project) -> anyhow::Result<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT result FROM platform.write_log WHERE idempotency_key = $1")
            .bind(CLAIM_KEY)
            .fetch_one(&mut project.admin().await?)
            .await?,
    )
}

/// Wait until a statement in the project database waits on a lock.
async fn lock_wait(project: &Project) -> anyhow::Result<()> {
    let mut observer = project.admin().await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_catalog.pg_stat_activity
             WHERE datname = pg_catalog.current_database() AND wait_event_type = 'Lock')",
        )
        .fetch_one(&mut observer)
        .await?
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("the second claim did not wait on the first")?
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_held_claim_of_a_new_key_commits_the_write_and_its_result() -> anyhow::Result<()> {
    let project = database::project().await?;
    let (pool, identity) = guest(&project).await?;
    admin_sql(&project, CLAIMED_TABLE).await?;
    let operation = claim_operation()?;
    let request = claim_request(&operation);

    let (write, outcome) = held_write(&pool, &identity, &request, 1).await?;
    ensure!(outcome.is_ok(), "the first statement of a new key failed");
    ensure!(
        write.claim_held().await?,
        "the claim of a new key did not hold"
    );
    commit_with_result(&write, &request, "first").await?;

    ensure!(
        claimed_ids(&project).await? == [1],
        "the write did not commit"
    );
    ensure!(
        stored_result(&project).await?.as_deref() == Some("first"),
        "the write log did not store the result"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_held_claim_of_a_committed_key_discards_the_run_and_finds_the_stored_result()
-> anyhow::Result<()> {
    let project = database::project().await?;
    let (pool, identity) = guest(&project).await?;
    admin_sql(&project, CLAIMED_TABLE).await?;
    let operation = claim_operation()?;
    let request = claim_request(&operation);
    let (first, _) = held_write(&pool, &identity, &request, 1).await?;
    ensure!(first.claim_held().await?, "the first claim did not hold");
    commit_with_result(&first, &request, "first").await?;

    let (repeat, outcome) = held_write(&pool, &identity, &request, 2).await?;
    ensure!(
        outcome.is_err(),
        "the statement behind a taken claim succeeded"
    );
    ensure!(
        !repeat.claim_held().await?,
        "the claim of a committed key held"
    );
    repeat.rollback().await?;

    ensure!(
        matches!(
            claim_again(&pool, &identity, &request).await?,
            Claim::Finished(result) if result == "first"
        ),
        "the repeated request did not find the stored result"
    );
    ensure!(
        claimed_ids(&project).await? == [1],
        "the repeated run changed the table"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_held_claim_waits_for_an_open_claim_of_its_key_and_finds_its_result() -> anyhow::Result<()>
{
    let project = database::project().await?;
    let (first_pool, identity) = guest(&project).await?;
    let second_pool = TestGuestPool::new(&project)?;
    admin_sql(&project, CLAIMED_TABLE).await?;
    let operation = claim_operation()?;
    let request = claim_request(&operation);
    let (first, _) = held_write(&first_pool, &identity, &request, 1).await?;

    let ((repeat, outcome), ()) =
        tokio::try_join!(held_write(&second_pool, &identity, &request, 2), async {
            lock_wait(&project).await?;
            ensure!(first.claim_held().await?, "the first claim did not hold");
            commit_with_result(&first, &request, "first").await
        })?;
    ensure!(
        outcome.is_err(),
        "the statement behind a taken claim succeeded"
    );
    ensure!(
        !repeat.claim_held().await?,
        "the claim held after the first claim of its key committed"
    );
    repeat.rollback().await?;

    ensure!(
        matches!(
            claim_again(&second_pool, &identity, &request).await?,
            Claim::Finished(result) if result == "first"
        ),
        "the repeated request did not find the stored result"
    );
    ensure!(
        claimed_ids(&project).await? == [1],
        "the repeated run changed the table"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_held_claim_after_a_rolled_back_claim_of_its_key_commits() -> anyhow::Result<()> {
    let project = database::project().await?;
    let (first_pool, identity) = guest(&project).await?;
    let second_pool = TestGuestPool::new(&project)?;
    admin_sql(&project, CLAIMED_TABLE).await?;
    let operation = claim_operation()?;
    let request = claim_request(&operation);
    let (first, _) = held_write(&first_pool, &identity, &request, 1).await?;

    let ((second, outcome), ()) =
        tokio::try_join!(held_write(&second_pool, &identity, &request, 2), async {
            lock_wait(&project).await?;
            anyhow::Ok(first.rollback().await?)
        })?;
    ensure!(
        outcome.is_ok(),
        "the statement after a rolled back claim failed"
    );
    ensure!(
        second.claim_held().await?,
        "the claim after a rolled back claim did not hold"
    );
    commit_with_result(&second, &request, "second").await?;

    ensure!(
        claimed_ids(&project).await? == [2],
        "the second write did not commit alone"
    );
    ensure!(
        stored_result(&project).await?.as_deref() == Some("second"),
        "the write log did not store the second result"
    );
    Ok(())
}

/// The claim of a write goes with its first statement. A write with two
/// cached statements closes one span for each statement and one for its
/// commit.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_write_with_two_statements_waits_for_three_trips() -> anyhow::Result<()> {
    let project = database::project().await?;
    let (pool, identity) = guest(&project).await?;
    admin_sql(&project, CLAIMED_TABLE).await?;
    let operation = claim_operation()?;
    // The first write prepares both statements on the one pooled connection.
    let warm_request = ClaimRequest {
        operation: &operation,
        key: "warm",
        bytes: b"warm",
    };
    let (warm, _) = held_write(&pool, &identity, &warm_request, 1).await?;
    query(&warm, CLAIMED_COUNT, Vec::new(), tracing::Span::none())
        .await?
        .map_err(|_| anyhow::anyhow!("the first count failed"))?;
    ensure!(warm.claim_held().await?, "the first claim did not hold");
    commit_with_result(&warm, &warm_request, "warm").await?;
    let connection = pool.acquire().await?;

    let closed = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(ClosedSpans(Arc::clone(&closed)));
    let trace = tracing::subscriber::set_default(subscriber);
    let request = claim_request(&operation);
    let (write, _) = begin_on_connection(
        connection,
        &identity,
        false,
        None,
        TIMEOUT_MS,
        Some(ClaimSend::WithFirstStatement(&request)),
    )
    .await?;
    for (sql, parameters) in [
        (CLAIMED_INSERT, vec![SqlValue::Int32(2)]),
        (CLAIMED_COUNT, Vec::new()),
    ] {
        query(
            &write,
            sql,
            parameters,
            tracing::info_span!("wamn.postgres"),
        )
        .await?
        .map_err(|_| anyhow::anyhow!("a statement of the write failed"))?;
    }
    ensure!(write.claim_held().await?, "the claim did not hold");
    commit_with_result(&write, &request, "second").await?;
    let trips = closed.load(Ordering::Relaxed);
    drop(trace);
    ensure!(trips == 3, "the write waited for {trips} trips");
    Ok(())
}
