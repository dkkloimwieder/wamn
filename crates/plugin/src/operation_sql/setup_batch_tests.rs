use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use futures_util::StreamExt as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_identity_protocol::AuthorityClass;
use wamn_package::canonical_name::CanonicalName;
use wamn_postgres::{GuestConnection, SessionIdentity, SqlError, prepare_identity};
use wamn_test_infrastructure::database::{self, Project};
use wamn_test_infrastructure::identity;

use super::test_pool::{TIMEOUT_MS, TestGuestPool};
use super::{
    Claim, ClaimRequest, ClaimSend, SqlValue, Transaction, begin_on_connection, begin_with_batch,
};

async fn caller(project: &Project) -> anyhow::Result<SessionIdentity> {
    let principal =
        identity::platform_principal_id(&mut project.admin().await?, "wamn:provisioning").await?;
    Ok(SessionIdentity {
        user_id: Some(principal),
        app: Some("receiving".parse()?),
        ..SessionIdentity::default()
    })
}

async fn admin_sql(project: &Project, sql: &'static str) -> anyhow::Result<()> {
    sqlx::raw_sql(sql)
        .execute(&mut project.admin().await?)
        .await?;
    Ok(())
}

async fn scalar(project: &Project, sql: &'static str) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(sql)
        .fetch_one(&mut project.admin().await?)
        .await?)
}

async fn query(
    transaction: &Transaction,
    sql: &str,
    parameters: Vec<SqlValue>,
) -> anyhow::Result<Result<Vec<Vec<SqlValue>>, SqlError>> {
    let mut rows = match transaction
        .query(
            InvocationExecution::default(),
            sql.to_owned(),
            parameters,
            tracing::Span::none(),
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

async fn begin(
    connection: GuestConnection,
    identity: &SessionIdentity,
    read: bool,
) -> anyhow::Result<Transaction> {
    let (transaction, _) =
        begin_on_connection(connection, identity, read, None, TIMEOUT_MS, None).await?;
    Ok(transaction)
}

/// Run `statement` once and roll back, so that the pooled connection keeps it prepared.
async fn prepare_on_pool(
    pool: &TestGuestPool,
    identity: &SessionIdentity,
    statement: &str,
) -> anyhow::Result<()> {
    let transaction = begin(pool.acquire().await?, identity, false).await?;
    query(&transaction, statement, Vec::new())
        .await?
        .map_err(|_| anyhow::anyhow!("the statement failed in a good transaction"))?;
    transaction.rollback().await?;
    Ok(())
}

const LOGGED_INSERT: &str = "INSERT INTO public.setup_example \
     VALUES (pg_catalog.nextval('public.setup_sequence')) RETURNING id";

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_failed_setup_batch_returns_its_error_and_the_statement_changes_nothing()
-> anyhow::Result<()> {
    let project = database::project().await?;
    let identity = caller(&project).await?;
    let pool = TestGuestPool::new(&project)?;
    admin_sql(
        &project,
        "CREATE SEQUENCE public.setup_sequence;
         CREATE TABLE public.setup_example (id bigint);
         GRANT USAGE ON SEQUENCE public.setup_sequence TO wamn_app;
         GRANT INSERT, SELECT ON public.setup_example TO wamn_app;",
    )
    .await?;
    // A cached statement leaves with the setup batch.
    prepare_on_pool(&pool, &identity, LOGGED_INSERT).await?;
    // The caller insert of the setup batch now fails after its BEGIN.
    admin_sql(
        &project,
        "REVOKE INSERT ON platform.tx_identity FROM wamn_app",
    )
    .await?;
    let position = "SELECT last_value FROM public.setup_sequence";
    let before = scalar(&project, position).await?;
    let transaction = begin(pool.acquire().await?, &identity, false).await?;
    let outcome = query(&transaction, LOGGED_INSERT, Vec::new()).await?;
    ensure!(
        matches!(outcome, Err(SqlError::PermissionDenied)),
        "the statement did not return the error of its setup batch"
    );
    transaction.rollback().await?;
    ensure!(
        scalar(&project, position).await? == before,
        "the statement behind the failed setup batch ran"
    );
    ensure!(
        scalar(&project, "SELECT count(*) FROM public.setup_example").await? == 0,
        "the statement behind the failed setup batch changed the table"
    );
    Ok(())
}

const STAMPED_INSERT: &str = "INSERT INTO public.stamped_example (id) \
     VALUES (pg_catalog.nextval('public.stamped_sequence'))";

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_statement_sent_when_begin_did_not_run_is_refused_by_the_row_rules() -> anyhow::Result<()>
{
    let project = database::project().await?;
    let identity = caller(&project).await?;
    let pool = TestGuestPool::new(&project)?;
    admin_sql(
        &project,
        "CREATE SEQUENCE public.stamped_sequence;
         CREATE TABLE public.stamped_example (
             id bigint PRIMARY KEY,
             created_at timestamptz, created_by uuid,
             updated_at timestamptz, updated_by uuid);
         CREATE TRIGGER stamp BEFORE INSERT OR UPDATE ON public.stamped_example
             FOR EACH ROW EXECUTE FUNCTION
             wamn_history.stamp_row('created_at','created_by','updated_at','updated_by');
         GRANT USAGE ON SEQUENCE public.stamped_sequence TO wamn_app;
         GRANT INSERT, SELECT ON public.stamped_example TO wamn_app;",
    )
    .await?;
    // A cached statement leaves with the setup batch.
    prepare_on_pool(&pool, &identity, STAMPED_INSERT).await?;
    let position = "SELECT last_value FROM public.stamped_sequence";
    let before = scalar(&project, position).await?;
    // Every value of a setup batch is escaped, so no caller input keeps BEGIN
    // from running. PostgreSQL parses a whole simple query before it runs any
    // part of it, so a syntax error appended to the batch does.
    let mut bound = prepare_identity(
        AuthorityClass::GuestSql,
        false,
        &(&identity).into(),
        TIMEOUT_MS,
    )?;
    bound.append_statement(sqlx::AssertSqlSafe("SELECT ("));
    let (transaction, _) = begin_with_batch(
        pool.acquire().await?,
        bound,
        &identity,
        false,
        TIMEOUT_MS,
        None,
    )
    .await?;
    let outcome = query(&transaction, STAMPED_INSERT, Vec::new()).await?;
    ensure!(
        matches!(&outcome, Err(SqlError::QueryError((code, _))) if code == "42601"),
        "the statement did not return the error of its setup batch"
    );
    transaction.rollback().await?;
    ensure!(
        scalar(&project, position).await? > before,
        "the statement did not run without its BEGIN"
    );
    ensure!(
        scalar(&project, "SELECT count(*) FROM public.stamped_example").await? == 0,
        "a statement with no caller row wrote a row"
    );
    Ok(())
}

/// A TCP relay in front of the test database. It counts the bytes that the
/// client sends and the answer rounds: each time the server answers after the
/// client sent data.
struct Relay {
    port: u16,
    rounds: Arc<Mutex<Rounds>>,
}

#[derive(Default)]
struct Rounds {
    client_sent: bool,
    count: usize,
    client_bytes: usize,
}

impl Relay {
    async fn start(target: (String, u16)) -> anyhow::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let rounds = Arc::new(Mutex::new(Rounds::default()));
        let counted = Arc::clone(&rounds);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let Ok(server) = TcpStream::connect((target.0.as_str(), target.1)).await else {
                    continue;
                };
                let (client_read, client_write) = client.into_split();
                let (server_read, server_write) = server.into_split();
                tokio::spawn(forward(
                    client_read,
                    server_write,
                    Arc::clone(&counted),
                    true,
                ));
                tokio::spawn(forward(
                    server_read,
                    client_write,
                    Arc::clone(&counted),
                    false,
                ));
            }
        });
        Ok(Self { port, rounds })
    }

    fn rounds(&self) -> usize {
        self.rounds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .count
    }

    /// The bytes that the client sent, after the sender and the relay ran.
    async fn client_bytes(&self) -> usize {
        // The connection task writes, then the relay reads. Each needs a turn.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        self.rounds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .client_bytes
    }
}

async fn forward(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    rounds: Arc<Mutex<Rounds>>,
    from_client: bool,
) {
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(read) = from.read(&mut buffer).await
        && read > 0
    {
        {
            let mut rounds = rounds.lock().unwrap_or_else(PoisonError::into_inner);
            if from_client {
                rounds.client_sent = true;
                rounds.client_bytes += read;
            } else if rounds.client_sent {
                rounds.client_sent = false;
                rounds.count += 1;
            }
        }
        if to.write_all(&buffer[..read]).await.is_err() {
            break;
        }
    }
}

const READ_BY_ID: &str =
    "SELECT value, pg_catalog.pg_backend_pid() FROM public.read_by_id_example WHERE id = $1";

async fn read_by_id(transaction: &Transaction) -> anyhow::Result<i32> {
    let rows = query(transaction, READ_BY_ID, vec![SqlValue::Int32(1)])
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

/// Run one read by id from `authorize` to `finish-read` and return the
/// answer rounds that it waited for and its backend.
async fn counted_read(
    pool: &TestGuestPool,
    identity: &SessionIdentity,
    relay: &Relay,
) -> anyhow::Result<(usize, i32)> {
    let connection = pool.acquire().await?;
    let before = relay.rounds();
    let sent = relay.client_bytes().await;
    let read = begin(connection, identity, true).await?;
    ensure!(
        relay.client_bytes().await == sent,
        "authorize sent data before the first statement"
    );
    let backend = read_by_id(&read).await?;
    read.finish_read(Some(InvocationExecution::default()))
        .await
        .map_err(|_| anyhow::anyhow!("the read did not finish"))?;
    Ok((relay.rounds() - before, backend))
}

/// A guest pool whose connections go through a relay.
async fn relayed_pool(project: &Project) -> anyhow::Result<(Relay, TestGuestPool)> {
    let mut url = project.login_url(wamn_role::APP_LOGIN)?;
    let target = (
        url.host_str().context("the login has a host")?.to_owned(),
        url.port().context("the login has a port")?,
    );
    let relay = Relay::start(target).await?;
    url.set_port(Some(relay.port))
        .map_err(|()| anyhow::anyhow!("set the relay port"))?;
    let pool = TestGuestPool::with_url(project, url)?;
    Ok((relay, pool))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_read_by_id_waits_for_one_trip() -> anyhow::Result<()> {
    let project = database::project().await?;
    let identity = caller(&project).await?;
    admin_sql(
        &project,
        "CREATE TABLE public.read_by_id_example (id integer PRIMARY KEY, value text);
         INSERT INTO public.read_by_id_example VALUES (1, 'one');
         GRANT SELECT ON public.read_by_id_example TO wamn_app;",
    )
    .await?;
    let (relay, pool) = relayed_pool(&project).await?;

    let (rounds, backend) = counted_read(&pool, &identity, &relay).await?;
    ensure!(
        rounds == 2,
        "a read by id with a new statement waited for {rounds} rounds"
    );
    let (rounds, cached_backend) = counted_read(&pool, &identity, &relay).await?;
    ensure!(
        cached_backend == backend,
        "the pool did not reuse the connection"
    );
    ensure!(
        rounds == 1,
        "a read by id with a cached statement waited for {rounds} rounds"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_read_with_no_statement_sends_nothing() -> anyhow::Result<()> {
    let project = database::project().await?;
    let identity = caller(&project).await?;
    let (relay, pool) = relayed_pool(&project).await?;
    let connection = pool.acquire().await?;
    let sent = relay.client_bytes().await;
    let read = begin(connection, &identity, true).await?;
    read.finish_read(Some(InvocationExecution::default()))
        .await
        .map_err(|_| anyhow::anyhow!("the read did not finish"))?;
    ensure!(
        relay.client_bytes().await == sent,
        "a read with no statement sent data"
    );
    Ok(())
}

/// Finish a read after `statement` and return whether its connection went
/// back to the pool.
async fn read_returns_its_connection(
    statement: &str,
    execution: InvocationExecution,
) -> anyhow::Result<bool> {
    let project = database::project().await?;
    let identity = caller(&project).await?;
    let pool = TestGuestPool::new(&project)?;
    let read = begin(pool.acquire().await?, &identity, true).await?;
    let backend = query(&read, "SELECT pg_catalog.pg_backend_pid()", Vec::new())
        .await?
        .map_err(|_| anyhow::anyhow!("the backend query failed"))?;
    let [row] = backend.as_slice() else {
        anyhow::bail!("the backend query did not return one row");
    };
    let [SqlValue::Int32(backend)] = row.as_slice() else {
        anyhow::bail!("the backend query returned an unexpected type");
    };
    query(&read, statement, Vec::new())
        .await?
        .map_err(|_| anyhow::anyhow!("the guest statement failed"))?;
    read.finish_read(Some(execution))
        .await
        .map_err(|_| anyhow::anyhow!("the read did not send its commit"))?;
    let mut connection = pool.acquire().await?;
    let pid: i32 = connection
        .connection()
        .client()
        .query_typed_one("SELECT pg_catalog.pg_backend_pid()", &[])
        .await?
        .try_get(0)?;
    connection.repool();
    Ok(pid == *backend)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_read_that_fails_the_reset_check_closes_its_connection() -> anyhow::Result<()> {
    let reused = read_returns_its_connection(
        "PREPARE guest_plan AS SELECT 1",
        InvocationExecution::default(),
    )
    .await?;
    ensure!(
        !reused,
        "the pool reused a connection with a guest statement"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_read_whose_commit_fails_closes_its_connection() -> anyhow::Result<()> {
    // The guest commit ends the transaction, so the host identity check fails.
    let reused = read_returns_its_connection("COMMIT", InvocationExecution::default()).await?;
    ensure!(
        !reused,
        "the pool reused a connection after a failed commit"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_read_commit_past_its_deadline_closes_its_connection() -> anyhow::Result<()> {
    let reused = read_returns_its_connection(
        "SELECT 1",
        InvocationExecution::new(tokio::time::Instant::now()),
    )
    .await?;
    ensure!(
        !reused,
        "the pool reused a connection with an unread answer"
    );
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

async fn begin_held_claim(
    pool: &TestGuestPool,
    identity: &SessionIdentity,
    request: &ClaimRequest<'_>,
) -> anyhow::Result<Transaction> {
    let (transaction, _) = begin_on_connection(
        pool.acquire().await?,
        identity,
        false,
        None,
        TIMEOUT_MS,
        Some(ClaimSend::WithFirstStatement(request)),
    )
    .await?;
    Ok(transaction)
}

/// Begin a write that holds its claim, and send its first statement.
async fn held_write(
    pool: &TestGuestPool,
    identity: &SessionIdentity,
    request: &ClaimRequest<'_>,
    id: i32,
) -> anyhow::Result<(Transaction, Result<Vec<Vec<SqlValue>>, SqlError>)> {
    let transaction = begin_held_claim(pool, identity, request).await?;
    let outcome = query(&transaction, CLAIMED_INSERT, vec![SqlValue::Int32(id)]).await?;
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
    let identity = caller(&project).await?;
    let pool = TestGuestPool::new(&project)?;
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
    let identity = caller(&project).await?;
    let pool = TestGuestPool::new(&project)?;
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
    let identity = caller(&project).await?;
    let first_pool = TestGuestPool::new(&project)?;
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
    let identity = caller(&project).await?;
    let first_pool = TestGuestPool::new(&project)?;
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

/// A claim at begin that waits past its time returns `StatementTimeout`. A
/// held claim returns the same refusal when the invocation deadline ends its
/// wait first.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_held_claim_that_waits_past_the_invocation_deadline_returns_statement_timeout()
-> anyhow::Result<()> {
    let project = database::project().await?;
    let identity = caller(&project).await?;
    let first_pool = TestGuestPool::new(&project)?;
    let second_pool = TestGuestPool::new(&project)?;
    admin_sql(&project, CLAIMED_TABLE).await?;
    let operation = claim_operation()?;
    let request = claim_request(&operation);
    let (first, _) = held_write(&first_pool, &identity, &request, 1).await?;

    let repeat = begin_held_claim(&second_pool, &identity, &request).await?;
    // The deadline ends the wait before the statement timeout does.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let outcome = repeat
        .query(
            InvocationExecution::new(deadline),
            CLAIMED_INSERT.to_owned(),
            vec![SqlValue::Int32(2)],
            tracing::Span::none(),
        )
        .await;
    ensure!(
        matches!(outcome, Err(SqlError::StatementTimeout)),
        "the statement behind the waiting claim did not time out"
    );
    ensure!(
        matches!(repeat.claim_held().await, Err(SqlError::StatementTimeout)),
        "the held claim did not return the statement timeout of a claim at begin"
    );
    repeat.rollback().await?;

    ensure!(first.claim_held().await?, "the first claim did not hold");
    commit_with_result(&first, &request, "first").await?;
    ensure!(
        claimed_ids(&project).await? == [1],
        "the timed out write changed the table"
    );
    Ok(())
}

/// Run one write with two statements from its claim to its commit and return
/// the answer rounds that it waited for.
async fn counted_write(
    pool: &TestGuestPool,
    identity: &SessionIdentity,
    relay: &Relay,
    request: &ClaimRequest<'_>,
    id: i32,
) -> anyhow::Result<usize> {
    let connection = pool.acquire().await?;
    let before = relay.rounds();
    let (write, _) = begin_on_connection(
        connection,
        identity,
        false,
        None,
        TIMEOUT_MS,
        Some(ClaimSend::WithFirstStatement(request)),
    )
    .await?;
    for (statement, parameters) in [
        (CLAIMED_INSERT, vec![SqlValue::Int32(id)]),
        (CLAIMED_COUNT, Vec::new()),
    ] {
        query(&write, statement, parameters)
            .await?
            .map_err(|_| anyhow::anyhow!("a statement of the write failed"))?;
    }
    ensure!(write.claim_held().await?, "the claim did not hold");
    commit_with_result(&write, request, "result").await?;
    Ok(relay.rounds() - before)
}

/// A move sends two statements. Its claim goes with the first statement, so
/// with cached statements it waits for the two statements and its commit.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_write_with_two_statements_waits_for_three_trips() -> anyhow::Result<()> {
    let project = database::project().await?;
    let identity = caller(&project).await?;
    admin_sql(&project, CLAIMED_TABLE).await?;
    let (relay, pool) = relayed_pool(&project).await?;
    let operation = claim_operation()?;
    // The first write prepares both statements on the one pooled connection.
    let first = ClaimRequest {
        operation: &operation,
        key: "first",
        bytes: b"first",
    };
    counted_write(&pool, &identity, &relay, &first, 1).await?;
    let rounds = counted_write(&pool, &identity, &relay, &claim_request(&operation), 2).await?;
    ensure!(
        rounds == 3,
        "a write with two cached statements waited for {rounds} rounds"
    );
    Ok(())
}
