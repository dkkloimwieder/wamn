//! Logged writes whose write-log claim goes with the first statement, through
//! the host's claim, run and settlement.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use futures_util::StreamExt as _;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::Instant;
use wamn_app::app_config::{AppOperation, AppOperationType};
use wamn_app::native_routes::bounded_node_deadline_ms;
use wamn_authentication::authorization::Authorization;
use wamn_engine::entry_operation::operation::Refusal;
use wamn_engine::invocation_scope::InvocationExecution;
use wamn_engine::operation::logged::{Entry, NodeOutcome};
use wamn_engine::operation::node_types::{Emission, ErrorDetail, NodeError};
use wamn_package::canonical_name::CanonicalName;
use wamn_postgres::{ResolvedCredential, SessionIdentity, WamnPostgres};
use wamn_test_infrastructure::database::{self, Project};
use wamn_test_infrastructure::identity;

use super::{OpenOperation, WriteSigning};
use crate::invocation::{AuthorizedInvocation, InvocationRequest};
use crate::operation_sql::SqlValue;
use crate::operation_sql::test_pool::{LocalGuestCredential, TIMEOUT_MS};
use crate::{OperationHost, PgError, scope_registry};

// No key: a run whose work the host failed to discard adds a second row.
const WRITTEN_TABLE: &str = "CREATE TABLE public.written_example (id integer);
     GRANT INSERT, SELECT ON public.written_example TO wamn_app;";

// The insert takes longer than the shortest run, so a run that starts after
// the deadline of its write cannot finish.
const WRITTEN_INSERT: &str = "INSERT INTO public.written_example \
     SELECT $1::integer FROM pg_catalog.pg_sleep(0.02)";

const KEY: &str = "key-1";

/// The time a write has before its deadline, unless a test sets it.
const RUN: Duration = Duration::from_secs(10);

/// A write time that ends while the claim waits for another write of its key.
const SHORT_RUN: Duration = Duration::from_millis(300);

/// The time after which a short write has passed its deadline.
const AFTER_SHORT_RUN: Duration = Duration::from_millis(600);

/// Holds the first run of a write open after its insert. The run reports on
/// `inserted`, and the value on `finish` says whether it answers or fails.
struct Pause {
    inserted: oneshot::Sender<()>,
    finish: oneshot::Receiver<bool>,
}

/// A pause, the receiver of its report, and the sender of its finish.
fn pause() -> (Pause, oneshot::Receiver<()>, oneshot::Sender<bool>) {
    let (inserted, reported) = oneshot::channel();
    let (finish, finished) = oneshot::channel();
    (
        Pause {
            inserted,
            finish: finished,
        },
        reported,
        finish,
    )
}

/// A host with one project database and the policy of one logged operation.
struct Writes {
    project: Project,
    host: Arc<OperationHost>,
    identity: SessionIdentity,
    operation: CanonicalName,
    policy: AppOperation,
}

impl Writes {
    async fn new(type_: AppOperationType) -> anyhow::Result<Self> {
        let project = database::project().await?;
        sqlx::raw_sql(WRITTEN_TABLE)
            .execute(&mut project.admin().await?)
            .await?;
        let principal =
            identity::platform_principal_id(&mut project.admin().await?, "wamn:provisioning")
                .await?;
        let key = wamn_registry::name::project_database_key(&project.database)
            .context("the test database name includes its project coordinates")?;
        let credential = LocalGuestCredential(ResolvedCredential {
            database_url: project.login_url(wamn_role::APP_LOGIN)?.into(),
            guest_pool_max_size: 4,
            platform_pool_max_size: 1,
            wait_timeout_ms: TIMEOUT_MS.into(),
            statement_timeout_ms: TIMEOUT_MS,
        });
        let pools = Arc::new(WamnPostgres::with_provider(Arc::new(credential)));
        let host = Arc::new(OperationHost::new(
            Arc::clone(&pools),
            Arc::new(Authorization::new(pools)),
            wamn_engine::engine::MEMORY_CAP_BYTES as u64,
            Arc::new(wamn_blobstore::client::ObjectStorage::default()),
        ));
        let identity = SessionIdentity {
            project: Some(key.triple().project),
            project_env_key: Some(key),
            user_id: Some(principal),
            app: Some("receiving".parse()?),
            ..SessionIdentity::default()
        };
        Ok(Self {
            project,
            host,
            identity,
            operation: "receiving:orders/place@1.0.0".parse()?,
            policy: AppOperation {
                component: "orders".into(),
                public: false,
                host_transaction: true,
                type_: Some(type_),
                idempotency_key: None,
                envelope_maximum: None,
                signed_result: None,
            },
        })
    }

    /// The operation of one request, in its own scope as an HTTP write has.
    fn open(&self, key: &str) -> Result<OpenOperation, Refusal> {
        let authority = AuthorizedInvocation::enter(
            &self.host.scopes,
            InvocationRequest {
                scope: format!("held-claim-test:{}", uuid::Uuid::new_v4()),
                identity: self.identity.clone(),
                context: None,
                caller: None,
                registered_operation: None,
                causation: None,
                invocation: None,
                read: false,
            },
        )
        .map_err(|_| Refusal::GrantDenied)?;
        Ok(OpenOperation {
            postgres: Arc::clone(&self.host),
            authority,
            operation: self.operation.clone(),
            key: key.to_owned(),
            source: None,
            settled: true,
            signed_result: None,
        })
    }

    /// Run one logged write of `input` that ends after `time`. Each run of the
    /// component inserts the `id` of its element and answers with it. `pause`
    /// holds the first run open after its insert.
    async fn write(
        &self,
        input: &Value,
        time: Duration,
        mut pause: Option<Pause>,
    ) -> anyhow::Result<Result<NodeOutcome, Refusal>> {
        let deadline = Instant::now() + time;
        OperationHost::invoke_logged_node(
            &self.operation,
            &self.policy,
            input,
            |key: &str| self.open(key),
            |scope: Arc<str>, input: String| {
                // Each run has the rest of the write's time, as an HTTP write
                // gives it, and at least the shortest node deadline.
                let remaining = deadline.saturating_duration_since(Instant::now());
                let run = bounded_node_deadline_ms(u64::try_from(remaining.as_millis()).ok());
                let run_deadline = Instant::now() + Duration::from_millis(run);
                run_insert(&self.host, scope, input, run_deadline, pause.take())
            },
            Entry::Workflow,
            WriteSigning {
                workload: "",
                deadline,
            },
        )
        .await
    }

    async fn rows(&self) -> anyhow::Result<Vec<i32>> {
        Ok(
            sqlx::query_scalar("SELECT id FROM public.written_example ORDER BY id")
                .fetch_all(&mut self.project.admin().await?)
                .await?,
        )
    }

    /// The stored result of each key.
    async fn stored(&self) -> anyhow::Result<Vec<Value>> {
        let results: Vec<String> =
            sqlx::query_scalar("SELECT result FROM platform.write_log ORDER BY idempotency_key")
                .fetch_all(&mut self.project.admin().await?)
                .await?;
        Ok(results
            .iter()
            .map(|result| serde_json::from_str(result))
            .collect::<Result<_, _>>()?)
    }

    /// Wait until a statement in the project database waits on a lock.
    async fn lock_wait(&self) -> anyhow::Result<()> {
        let mut observer = self.project.admin().await?;
        tokio::time::timeout(RUN, async {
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

    /// Run a write that holds `KEY` open, and a second write of `second`
    /// with `second_time` once the first has inserted. After the second claim
    /// waits on the first and `before_finish` passes, the first ends as
    /// `commit` says. Returns the outcome of the second write.
    async fn write_behind_open_key(
        &self,
        second: &Value,
        second_time: Duration,
        before_finish: Duration,
        commit: bool,
    ) -> anyhow::Result<anyhow::Result<Result<NodeOutcome, Refusal>>> {
        let (held, inserted, finish) = pause();
        let first_input = json!([element(KEY, 1)]);
        let first = self.write(&first_input, RUN, Some(held));
        let behind = async {
            inserted.await?;
            let (finished, outcome) = tokio::join!(
                async {
                    self.lock_wait().await?;
                    tokio::time::sleep(before_finish).await;
                    finish
                        .send(commit)
                        .map_err(|_| anyhow::anyhow!("the first write ended early"))
                },
                self.write(second, second_time, None),
            );
            finished?;
            anyhow::Ok(outcome)
        };
        let (_, outcome) = tokio::try_join!(first, behind)?;
        Ok(outcome)
    }
}

/// One run of the component: insert the element's `id` in the transaction of
/// `scope`. Its dispatch ends at `deadline`, whether or not the statement answered.
///
/// This stands in for `ComponentTarget::call` and the `transaction-query` host
/// call. Both need a running component instance, which a library test has not:
/// `dispatch_guest_call` takes a `DispatchTarget` of the runtime, and the host
/// call takes the `Accessor` of a component store. The stand-in sets the scope
/// execution and ends the dispatch at the deadline, as `ComponentTarget::call`
/// and `dispatch_guest_call` do.
async fn run_insert(
    host: &OperationHost,
    scope: Arc<str>,
    input: String,
    deadline: Instant,
    pause: Option<Pause>,
) -> anyhow::Result<NodeOutcome> {
    let [element]: [Value; 1] = serde_json::from_str(&input)?;
    let id = i32::try_from(element["id"].as_i64().context("the element has an id")?)?;
    host.scopes
        .set_execution(&scope, InvocationExecution::new(deadline))?;
    let execution = host.scopes.execution(&scope).context("the scope is open")?;
    let transaction = scope_registry::operation_transaction_for(&host.scopes, &scope)
        .context("the write has a transaction")?;
    tokio::time::timeout_at(deadline, async {
        let mut rows = transaction
            .session
            .query(
                execution,
                WRITTEN_INSERT.to_owned(),
                vec![SqlValue::Int32(id)],
                tracing::Span::none(),
            )
            .await?;
        while rows.batches.next().await.is_some() {}
        rows.finished.await??;
        if let Some(Pause { inserted, finish }) = pause {
            let _ = inserted.send(());
            if !finish.await? {
                return Ok(Err(NodeError::Terminal(ErrorDetail {
                    code: Some("refused".into()),
                    message: "the run refused".into(),
                })));
            }
        }
        anyhow::Ok(Ok(Emission {
            payload: json!([{"request_id": element["request_id"], "value": {"id": id}}])
                .to_string(),
            port: None,
        }))
    })
    .await
    .context("component dispatch deadline elapsed")?
}

fn element(key: &str, id: i32) -> Value {
    json!({"request_id": key, "id": id})
}

/// The answers of a write that the host delivered.
fn answers(outcome: Result<NodeOutcome, Refusal>) -> anyhow::Result<Value> {
    match outcome {
        Ok(Ok(emission)) => Ok(serde_json::from_str(&emission.payload)?),
        other => anyhow::bail!("the write was not delivered: {other:?}"),
    }
}

fn answer(key: &str, id: i32) -> Value {
    json!({"request_id": key, "value": {"id": id}})
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_new_key_commits_its_write_and_its_result() -> anyhow::Result<()> {
    let writes = Writes::new(AppOperationType::Write).await?;
    let outcome = writes.write(&json!([element(KEY, 1)]), RUN, None).await?;
    ensure!(answers(outcome)? == json!([answer(KEY, 1)]));
    ensure!(writes.rows().await? == [1], "the write did not commit");
    ensure!(
        writes.stored().await? == [json!({"value": {"id": 1}})],
        "the write log did not store the result"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_committed_key_answers_with_its_stored_result() -> anyhow::Result<()> {
    let writes = Writes::new(AppOperationType::Write).await?;
    let input = json!([element(KEY, 1)]);
    answers(writes.write(&input, RUN, None).await?)?;
    let repeat = writes.write(&input, RUN, None).await?;
    ensure!(answers(repeat)? == json!([answer(KEY, 1)]));
    ensure!(
        writes.rows().await? == [1],
        "the repeated run changed the table"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_key_held_by_an_open_write_answers_with_its_result_after_the_commit() -> anyhow::Result<()>
{
    let writes = Writes::new(AppOperationType::Write).await?;
    let outcome = writes
        .write_behind_open_key(&json!([element(KEY, 1)]), RUN, Duration::ZERO, true)
        .await??;
    ensure!(answers(outcome)? == json!([answer(KEY, 1)]));
    ensure!(
        writes.rows().await? == [1],
        "the repeated run changed the table"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_key_held_by_a_write_that_rolls_back_commits_the_second_write() -> anyhow::Result<()> {
    let writes = Writes::new(AppOperationType::Write).await?;
    let outcome = writes
        .write_behind_open_key(&json!([element(KEY, 2)]), RUN, Duration::ZERO, false)
        .await??;
    ensure!(answers(outcome)? == json!([answer(KEY, 2)]));
    ensure!(
        writes.rows().await? == [2],
        "the second write did not commit alone"
    );
    ensure!(writes.stored().await? == [json!({"value": {"id": 2}})]);
    Ok(())
}

/// The run of the second write ends while its claim waits. The host reads the
/// claim answer after the run and answers with the stored result.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_key_committed_after_the_deadline_answers_with_its_stored_result() -> anyhow::Result<()> {
    let writes = Writes::new(AppOperationType::Write).await?;
    let outcome = writes
        .write_behind_open_key(&json!([element(KEY, 1)]), SHORT_RUN, AFTER_SHORT_RUN, true)
        .await??;
    ensure!(answers(outcome)? == json!([answer(KEY, 1)]));
    ensure!(
        writes.rows().await? == [1],
        "the repeated run changed the table"
    );
    Ok(())
}

/// The run of the second write ends while its claim waits. The claim then
/// holds, so the host rolls the run back, claims the key at begin and runs the
/// component again. That run starts after the deadline of the write, as a run
/// after a claim at begin does when the claim answers after the deadline.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_key_rolled_back_after_the_deadline_runs_the_second_write_again_past_its_deadline()
-> anyhow::Result<()> {
    let writes = Writes::new(AppOperationType::Write).await?;
    let outcome = writes
        .write_behind_open_key(&json!([element(KEY, 2)]), SHORT_RUN, AFTER_SHORT_RUN, false)
        .await?;
    let error = outcome
        .err()
        .context("the run after the deadline finished")?;
    ensure!(
        format!("{error:#}").contains("component dispatch deadline elapsed"),
        "the write failed for another reason: {error:#}"
    );
    ensure!(writes.rows().await?.is_empty(), "a write committed");
    ensure!(writes.stored().await?.is_empty(), "a result was stored");
    Ok(())
}

/// A claim at begin that waits past the statement timeout returns
/// `StatementTimeout`. A held claim returns the same refusal after its run ended.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_claim_that_waits_past_the_statement_timeout_is_refused() -> anyhow::Result<()> {
    let writes = Writes::new(AppOperationType::Write).await?;
    let outcome = writes
        .write_behind_open_key(
            &json!([element(KEY, 1)]),
            SHORT_RUN,
            Duration::from_millis(TIMEOUT_MS.into()) + SHORT_RUN,
            true,
        )
        .await??;
    ensure!(
        matches!(outcome, Err(Refusal::Postgres(PgError::StatementTimeout))),
        "the claim did not return the statement timeout: {outcome:?}"
    );
    ensure!(
        writes.rows().await? == [1],
        "the timed out write changed the table"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_delete_stores_its_known_result_and_answers_a_repeat_with_it() -> anyhow::Result<()> {
    let writes = Writes::new(AppOperationType::Delete).await?;
    let input = json!([element(KEY, 1)]);
    let outcome = writes.write(&input, RUN, None).await?;
    ensure!(answers(outcome)? == json!([answer(KEY, 1)]));
    let deleted: Value = serde_json::from_str(crate::write_log::DELETED_RESULT)?;
    ensure!(
        writes.stored().await? == [deleted.clone()],
        "the write log did not store the known result"
    );
    let repeat = answers(writes.write(&input, RUN, None).await?)?;
    let mut expected = deleted;
    expected["request_id"] = KEY.into();
    ensure!(repeat == json!([expected]));
    ensure!(
        writes.rows().await? == [1],
        "the repeated run changed the table"
    );
    Ok(())
}

/// Each element claims its own key. A taken key claims again at begin, and the
/// next element holds its claim again.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_write_with_several_elements_answers_each_key() -> anyhow::Result<()> {
    let writes = Writes::new(AppOperationType::Write).await?;
    answers(writes.write(&json!([element(KEY, 1)]), RUN, None).await?)?;
    let outcome = writes
        .write(
            &json!([element(KEY, 1), element("key-2", 2), element("key-3", 3)]),
            RUN,
            None,
        )
        .await?;
    ensure!(answers(outcome)? == json!([answer(KEY, 1), answer("key-2", 2), answer("key-3", 3)]));
    ensure!(
        writes.rows().await? == [1, 2, 3],
        "the write did not commit each new key once"
    );
    Ok(())
}
