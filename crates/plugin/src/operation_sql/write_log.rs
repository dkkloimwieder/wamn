//! Operation claims and outcomes in the write log.

use postgres_protocol::escape;
use sqlx::Row as _;
use sqlx::postgres::{PgDatabaseError, PgRow as Row, PgSeverity};
use std::fmt::Write as _;
use tracing::Instrument as _;

use wamn_engine::invocation_scope::InvocationExecution;
use wamn_postgres::{ConnectionGuard, SqlError, WamnPostgres, map_pg_error};

use super::identity::finish_guest_transaction;
use super::query::interrupted_sql_error;
use super::transaction::{Transaction, restore_connection, take_conn};
use super::values::checkout_pg_error;
use super::{Claim, CommitFailure, DatabaseTarget};

// Autocommit can borrow any guest connection. These statements qualify all
// functions and casts whose names use the search path.
// The app role reaches `platform.write_log` only through the platform functions
// of `deploy/sql/project/0002_write_log_functions.sql`.

/// Insert the claim of one key, or nothing when a committed row holds the key.
///
/// An uncommitted row of another transaction makes this insert wait until that
/// transaction ends. A commit makes it return no row, and a rollback lets it
/// insert.
const CLAIM_SQL: &str = "SELECT * FROM platform.claim_write_log($1::pg_catalog.text, \
     $2::pg_catalog.text, $3::pg_catalog.bytea)";

/// Read the request, the result and the age that a committed claim of one key holds.
const READ_SQL: &str =
    "SELECT * FROM platform.read_write_log($1::pg_catalog.text, $2::pg_catalog.text)";

/// Store the result in a committed claim that has none.
const COMPLETE_SQL: &str = "SELECT * FROM platform.complete_write_log($1::pg_catalog.text, \
     $2::pg_catalog.text, $3::pg_catalog.text)";

/// The SQLSTATE of `platform.require_caller` when the transaction has no
/// caller, because application SQL ended the host transaction.
const CALLER_REQUIRED: &str = "WAMN3";

/// Finish the claim and commit in one batch. A write checks its caller before
/// the commit, through the finish when it has one.
pub(super) async fn commit_transaction(
    mut connection: ConnectionGuard,
    finish: Option<&[String; 3]>,
    read: bool,
    statement_timeout_ms: u32,
    execution: &InvocationExecution,
) -> Result<(), CommitFailure> {
    let mut batch = format!("SET LOCAL statement_timeout = '{statement_timeout_ms}ms';");
    match finish {
        Some([operation, key, output]) => write!(
            batch,
            "SELECT 1 / count(*)::integer \
             FROM platform.finish_write_log({}::text, {}::text, {}::text);",
            escape::escape_literal(operation),
            escape::escape_literal(key),
            escape::escape_literal(output),
        )
        .expect("writing write log completion to String cannot fail"),
        None if !read => batch.push_str("SELECT platform.require_caller();"),
        None => {}
    }
    batch.push_str("COMMIT;");
    let commit_statement = 2 + usize::from(finish.is_some() || !read);
    let mut statements_completed = 0;
    let result = execution
        .run(finish_guest_transaction(
            connection.connection(),
            batch,
            statement_timeout_ms,
            &mut statements_completed,
            tracing::info_span!("wamn.postgres.commit", write_log.result = finish.is_some()),
        ))
        .await;
    match result {
        Some(Ok(())) => connection.repool(),
        Some(Err(_)) if statements_completed >= commit_statement => {
            tracing::warn!("guest database session reset failed");
        }
        Some(Err(error)) => {
            let database = error
                .as_database_error()
                .and_then(|error| error.try_downcast_ref::<PgDatabaseError>());
            // A refusal before any statement completes leaves the outcome unknown.
            // So does a write with no caller: application SQL ended the host
            // transaction, and a claim stays open.
            let refused = database.is_some_and(|error| {
                error.severity() == PgSeverity::Error && error.code() != CALLER_REQUIRED
            });
            return Err(if refused && statements_completed > 0 {
                CommitFailure::RolledBack(map_pg_error(&error))
            } else {
                CommitFailure::Uncertain(map_pg_error(&error))
            });
        }
        None if statements_completed >= commit_statement => drop(connection),
        None => {
            return Err(CommitFailure::Uncertain(interrupted_sql_error(execution)));
        }
    }
    Ok(())
}

/// Free the key of a two-step claim whose request element was refused.
const RELEASE_SQL: &str =
    "SELECT * FROM platform.release_write_log($1::pg_catalog.text, $2::pg_catalog.text)";

/// The write log operation of one operation: the operation without its
/// `@version`.
fn log_operation(operation: &wamn_package::canonical_name::CanonicalName) -> &str {
    operation
        .as_str()
        .split_once('@')
        .map_or(operation.as_str(), |(operation, _)| operation)
}

pub(super) fn claim_sql(request: &super::ClaimRequest<'_>) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(format!(
        "SELECT * FROM platform.claim_write_log({}::pg_catalog.text, {}::pg_catalog.text, \
         pg_catalog.decode({}, 'hex'))",
        escape::escape_literal(log_operation(request.operation)),
        escape::escape_literal(request.key),
        escape::escape_literal(&hex::encode(request.bytes)),
    ))
}

type LogQuery = sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments>;
type LogSpan = fn() -> tracing::Span;

enum ClaimStep {
    Insert,
    Read,
}

/// Claim opaque request bytes on either the operation transaction or an autocommit connection.
async fn claim_with<F, Fut>(
    operation: &wamn_package::canonical_name::CanonicalName,
    key: &str,
    request: &[u8],
    mut step: ClaimStep,
    run: F,
) -> Result<Claim, SqlError>
where
    F: Fn(LogQuery, LogSpan) -> Fut,
    Fut: Future<Output = Result<Vec<Row>, SqlError>>,
{
    let operation = log_operation(operation);
    loop {
        if matches!(step, ClaimStep::Insert) {
            let insert = sqlx::query(CLAIM_SQL)
                .bind(operation)
                .bind(key)
                .bind(request);
            if !run(insert, || {
                tracing::info_span!("wamn.postgres.write_log.claim")
            })
            .await?
            .is_empty()
            {
                return Ok(Claim::New);
            }
        }
        let rows = run(sqlx::query(READ_SQL).bind(operation).bind(key), || {
            tracing::info_span!("wamn.postgres.write_log.read")
        })
        .await?;
        let Some(row) = rows.first() else {
            // Retention or a refused call can remove the conflicting claim.
            step = ClaimStep::Insert;
            continue;
        };
        let stored: &[u8] = row.get(0);
        if stored != request {
            return Ok(Claim::Conflict);
        }
        return Ok(match row.get::<Option<String>, _>(1) {
            Some(result) => Claim::Finished(result),
            None => unfinished(row.get(2)),
        });
    }
}

/// Allow five seconds for database clock adjustments relative to the host's monotonic clock.
const CLAIM_CLOCK_SKEW: std::time::Duration = std::time::Duration::from_secs(5);

fn unfinished(age_seconds: f64) -> Claim {
    if age_seconds > (wamn_app::MAX_HOST_CALL_DURATION + CLAIM_CLOCK_SKEW).as_secs_f64() {
        Claim::OutcomeUnknown
    } else {
        Claim::InProgress
    }
}

/// Return whether completing the claim changed an open record.
async fn complete_with<F, Fut>(
    operation: &wamn_package::canonical_name::CanonicalName,
    key: &str,
    result: String,
    run: F,
) -> Result<bool, SqlError>
where
    F: Fn(LogQuery, LogSpan) -> Fut,
    Fut: Future<Output = Result<Vec<Row>, SqlError>>,
{
    let rows = run(
        sqlx::query(COMPLETE_SQL)
            .bind(log_operation(operation))
            .bind(key)
            .bind(result),
        || tracing::info_span!("wamn.postgres.write_log.record_result"),
    )
    .await?;
    Ok(!rows.is_empty())
}

impl Transaction {
    pub(crate) async fn read_claim(
        &self,
        request: &super::ClaimRequest<'_>,
    ) -> Result<Claim, SqlError> {
        claim_with(
            request.operation,
            request.key,
            request.bytes,
            ClaimStep::Read,
            |query, span| self.log_statement(query, span),
        )
        .await
    }

    pub(super) fn stage_result(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
        result: String,
    ) {
        *self
            .finish
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some([log_operation(operation).to_owned(), key.to_owned(), result]);
    }

    /// Run one write log statement on this transaction's connection.
    async fn log_statement(&self, query: LogQuery, span: LogSpan) -> Result<Vec<Row>, SqlError> {
        let state = &self.state;
        let mut connection = ConnectionGuard::new(take_conn(state)?);
        let result = query
            .fetch_all(connection.connection())
            .instrument(span())
            .await
            .map_err(|error| map_pg_error(&error));
        match result {
            Ok(rows) => {
                restore_connection(connection, state);
                Ok(rows)
            }
            Err(error) => {
                // A failed statement aborts the transaction, so its connection
                // goes: the owner's commit then refuses, and nothing commits.
                if let Ok(mut transaction) = state.lock() {
                    transaction.finished = true;
                }
                drop(connection);
                Err(error)
            }
        }
    }
}

/// Autocommit statements for requests without an operation transaction.
pub(super) struct WriteLog<'a> {
    pub(super) postgres: &'a WamnPostgres,
    pub(super) target: DatabaseTarget<'a>,
}

fn require_open_claim(changed: bool) -> Result<(), SqlError> {
    if changed {
        Ok(())
    } else {
        Err(SqlError::QueryError((
            "P0002".to_owned(),
            "claim is not open".to_owned(),
        )))
    }
}

impl WriteLog<'_> {
    /// Commit a claim before a call that has external effects.
    pub(super) async fn claim(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
        request: Vec<u8>,
    ) -> Result<Claim, SqlError> {
        claim_with(
            operation,
            key,
            &request,
            ClaimStep::Insert,
            |query, span| self.statement(query, span),
        )
        .await
    }

    /// Record late completion without changing an already completed outcome.
    pub(super) async fn complete(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
        result: String,
    ) -> Result<(), SqlError> {
        let changed = self.complete_claim(operation, key, result).await?;
        require_open_claim(changed)
    }

    async fn complete_claim(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
        result: String,
    ) -> Result<bool, SqlError> {
        complete_with(operation, key, result, |query, span| {
            self.statement(query, span)
        })
        .await
    }

    /// Release a refused external claim without recording a result.
    pub(super) async fn release_claim(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
    ) -> Result<(), SqlError> {
        let changed = self.release_open_claim(operation, key).await?;
        require_open_claim(changed)
    }

    async fn release_open_claim(
        &self,
        operation: &wamn_package::canonical_name::CanonicalName,
        key: &str,
    ) -> Result<bool, SqlError> {
        let rows = self
            .statement(
                sqlx::query(RELEASE_SQL)
                    .bind(log_operation(operation))
                    .bind(key),
                || tracing::info_span!("wamn.postgres.write_log.release"),
            )
            .await?;
        Ok(!rows.is_empty())
    }

    /// Run one write log statement alone, so it commits at once.
    async fn statement(&self, query: LogQuery, span: LogSpan) -> Result<Vec<Row>, SqlError> {
        let (mut connection, _pool) = self
            .postgres
            .checkout_guest(self.target.project, self.target.env)
            .await
            .map_err(checkout_pg_error)?;
        let result = query.fetch_all(&mut *connection).instrument(span()).await;
        match result {
            Ok(rows) => Ok(rows),
            Err(error) => {
                self.postgres.destroy(connection);
                Err(map_pg_error(&error))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, sync::Arc, time::Duration};

    use anyhow::Context as _;
    use wamn_app::ingress::{AuthenticatedCaller, CredentialType};
    use wamn_authentication::authorization::Authorization;
    use wamn_engine::invocation_scope::InvocationExecution;
    use wamn_identity_protocol::{AuthorityClass, workload_role::WorkloadRoleFamily};
    use wamn_package::canonical_name::CanonicalName;
    use wamn_postgres::{
        CredentialProvider, GuestStatementCache, ResolvedCredential, SessionIdentity, WamnPostgres,
    };
    use wamn_registry::{ProjectEnvKey, ProjectId};
    use wamn_routes::host_wire::NumberCounterSetRequest;
    use wamn_routes::{HostOperation, HostRouteSet};
    use wamn_test_infrastructure::{database, identity};

    use crate::number_counter::{NumberSet, NumberSetErrorType, set_number};
    use crate::{OperationHost, PgError};

    use super::super::{ClaimRequest, CommitFailure, DatabaseTarget, begin_on_connection};
    use super::{Claim, ClaimStep, ConnectionGuard, WriteLog, claim_with};

    // The test database listens on a local port instead of the project service address.
    struct LocalGuestCredential(ResolvedCredential);

    #[async_trait::async_trait]
    impl CredentialProvider for LocalGuestCredential {
        async fn resolve(
            &self,
            _project: &ProjectId,
            class: AuthorityClass,
            _project_env_key: Option<&ProjectEnvKey>,
        ) -> anyhow::Result<Option<ResolvedCredential>> {
            Ok((class == AuthorityClass::GuestSql).then(|| self.0.clone()))
        }
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn claim_wait_in_begin_returns_statement_timeout() -> anyhow::Result<()> {
        let project = database::project().await?;
        let principal =
            identity::platform_principal_id(&mut project.admin().await?, "wamn:provisioning")
                .await?;
        let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
        let pool =
            sqlx::PgPool::connect_with(wamn_postgres::connect_options(login.as_str()).await?)
                .await?;
        let project_env = wamn_registry::name::project_database_key(&project.database)
            .context("the test database name includes its project coordinates")?;
        let (attachment_id, attachment) = HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == HostOperation::NumberCounterSet)
            .context("the number counter set route is registered")?;
        let operation = attachment.operation.clone().into();
        let set = NumberCounterSetRequest {
            app: "widget".parse()?,
            sequence: "sequence".into(),
            counter: "counter".into(),
            key: String::new(),
            value: 1,
        };
        let caller = AuthenticatedCaller::new(
            attachment_id.clone(),
            principal,
            CredentialType::Session,
            false,
            [attachment.reference.clone()].into(),
            None,
        );
        let credential = LocalGuestCredential(ResolvedCredential {
            database_url: login.into(),
            guest_pool_max_size: 1,
            platform_pool_max_size: 1,
            wait_timeout_ms: 5000,
            statement_timeout_ms: 1000,
        });
        let pools = Arc::new(WamnPostgres::with_provider(Arc::new(credential)));
        let authorization = Arc::new(Authorization::new(Arc::clone(&pools)));
        let host = OperationHost::new(
            pools,
            authorization,
            wamn_engine::engine::MEMORY_CAP_BYTES as u64,
            Arc::new(wamn_blobstore::client::ObjectStorage::default()),
        );
        let identity = SessionIdentity {
            user_id: Some(principal),
            app: Some(set.app.clone()),
            ..SessionIdentity::default()
        };
        let statements = GuestStatementCache::new(1);
        let request = ClaimRequest {
            operation: &operation,
            key: "quote' and backslash\\",
            bytes: &[0, 0xff],
        };
        let (holder, _) = begin_on_connection(
            ConnectionGuard::new(pool.acquire().await?),
            &identity,
            false,
            None,
            5000,
            &statements,
            None,
        )
        .await?;
        let claim = claim_with(
            request.operation,
            request.key,
            request.bytes,
            ClaimStep::Insert,
            |query, span| holder.log_statement(query, span),
        )
        .await?;
        assert!(matches!(claim, Claim::New));

        let error = set_number(
            &host,
            &project_env.triple().project,
            &project_env,
            caller,
            &attachment.operation,
            request.key,
            NumberSet::Counter(&set),
        )
        .await
        .expect_err("an open claim makes the number set wait until its statement times out");
        let cause = error
            .source()
            .and_then(|source| source.downcast_ref::<PgError>());
        assert!(
            matches!(cause, Some(PgError::StatementTimeout)),
            "unexpected cause for the number set error: {error}"
        );
        assert!(
            matches!(error.error_type(), NumberSetErrorType::ClaimRequest),
            "unexpected number set error: {error}"
        );
        holder.rollback().await?;
        Ok(())
    }

    /// Host connections of the app login to the test project database.
    struct GuestDatabase {
        postgres: WamnPostgres,
        project: ProjectId,
        project_env: ProjectEnvKey,
    }

    impl GuestDatabase {
        fn new(login: &url::Url, database: &str, pool_size: usize) -> anyhow::Result<Self> {
            let credential = LocalGuestCredential(ResolvedCredential {
                database_url: login.clone().into(),
                guest_pool_max_size: pool_size,
                platform_pool_max_size: 1,
                wait_timeout_ms: 5000,
                statement_timeout_ms: 5000,
            });
            let project_env = wamn_registry::name::project_database_key(database)
                .context("the test database name includes its project coordinates")?;
            Ok(Self {
                postgres: WamnPostgres::with_provider(Arc::new(credential)),
                project: project_env.triple().project,
                project_env,
            })
        }

        fn write_log(&self) -> WriteLog<'_> {
            WriteLog {
                postgres: &self.postgres,
                target: DatabaseTarget {
                    project: &self.project,
                    env: &self.project_env,
                },
            }
        }
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn a_committed_key_answers_its_claim() -> anyhow::Result<()> {
        let project = database::project().await?;
        let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
        let guest = GuestDatabase::new(&login, &project.database, 2)?;
        let log = guest.write_log();
        let operation: CanonicalName = "fixture:widget/create@1.0.0".parse()?;
        let request = vec![0, 0xff];

        let claim = log.claim(&operation, "first", request.clone()).await?;
        assert!(matches!(claim, Claim::New), "{claim:?}");
        let claim = log.claim(&operation, "first", request.clone()).await?;
        assert!(matches!(claim, Claim::InProgress), "{claim:?}");
        let claim = log.claim(&operation, "first", vec![1]).await?;
        assert!(matches!(claim, Claim::Conflict), "{claim:?}");
        log.complete(&operation, "first", "done".to_owned()).await?;
        let claim = log.claim(&operation, "first", request.clone()).await?;
        assert!(
            matches!(&claim, Claim::Finished(result) if result == "done"),
            "{claim:?}"
        );

        log.claim(&operation, "second", request.clone()).await?;
        log.release_claim(&operation, "second").await?;
        let claim = log.claim(&operation, "second", request).await?;
        assert!(matches!(claim, Claim::New), "{claim:?}");
        Ok(())
    }

    /// Two host pods serve one environment: each opens its whole guest pool, and a key
    /// that one pod finished answers the other pod with the stored result.
    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn two_host_pods_share_the_project_database() -> anyhow::Result<()> {
        let capacity = database::HostCapacity {
            host_pods: 2,
            guest_pool_size: 32,
        };
        let project = database::project_for(capacity).await?;
        let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
        let pool_size = usize::try_from(capacity.guest_pool_size)?;
        let first = GuestDatabase::new(&login, &project.database, pool_size)?;
        let second = GuestDatabase::new(&login, &project.database, pool_size)?;

        // Every pod holds its whole guest pool at once, and the database refuses none.
        let checkouts = futures_util::future::try_join_all(
            [&first, &second]
                .into_iter()
                .flat_map(|pod| std::iter::repeat_n(pod, pool_size))
                .map(|pod| pod.postgres.checkout_guest(&pod.project, &pod.project_env)),
        )
        .await?;
        drop(checkouts);

        let operation: CanonicalName = "fixture:widget/create@1.0.0".parse()?;
        let request = vec![0, 0xff];
        let claim = first
            .write_log()
            .claim(&operation, "repeated", request.clone())
            .await?;
        assert!(matches!(claim, Claim::New), "{claim:?}");
        let claim = second
            .write_log()
            .claim(&operation, "repeated", request.clone())
            .await?;
        assert!(matches!(claim, Claim::InProgress), "{claim:?}");
        first
            .write_log()
            .complete(&operation, "repeated", "done".to_owned())
            .await?;
        let claim = second
            .write_log()
            .claim(&operation, "repeated", request)
            .await?;
        assert!(
            matches!(&claim, Claim::Finished(result) if result == "done"),
            "{claim:?}"
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn a_key_of_an_open_transaction_waits_for_its_end() -> anyhow::Result<()> {
        let project = database::project().await?;
        let principal =
            identity::platform_principal_id(&mut project.admin().await?, "wamn:provisioning")
                .await?;
        let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
        let guest = GuestDatabase::new(&login, &project.database, 2)?;
        let holders =
            sqlx::PgPool::connect_with(wamn_postgres::connect_options(login.as_str()).await?)
                .await?;
        let mut observer = database::observer(&project.postgres, &project.database).await?;
        let identity = SessionIdentity {
            user_id: Some(principal),
            app: Some("widget".parse()?),
            ..SessionIdentity::default()
        };
        let statements = GuestStatementCache::new(1);
        let operation: CanonicalName = "fixture:widget/create@1.0.0".parse()?;
        let bytes = [0, 0xff];

        for commit in [true, false] {
            let key = if commit { "committed" } else { "rolled-back" };
            let request = ClaimRequest {
                operation: &operation,
                key,
                bytes: &bytes,
            };
            let mut started = false;
            let (holder, claimed) = begin_on_connection(
                ConnectionGuard::new(holders.acquire().await?),
                &identity,
                false,
                None,
                5000,
                &statements,
                Some((&request, &mut started)),
            )
            .await?;
            assert!(claimed);
            holder.stage_finish(&operation, key, "done".to_owned());

            let (claim, ()) = tokio::try_join!(
                async {
                    anyhow::Ok(
                        guest
                            .write_log()
                            .claim(&operation, key, bytes.to_vec())
                            .await?,
                    )
                },
                async {
                    tokio::time::timeout(Duration::from_secs(10), async {
                        while !sqlx::query_scalar::<_, bool>(
                            "SELECT EXISTS (SELECT FROM pg_catalog.pg_locks \
                             WHERE locktype = 'transactionid' AND NOT granted)",
                        )
                        .fetch_one(&mut observer)
                        .await?
                        {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        anyhow::Ok(())
                    })
                    .await
                    .context("the second claim did not wait for the open transaction")??;
                    if commit {
                        holder
                            .commit(Some(InvocationExecution::default()))
                            .await
                            .map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
                    } else {
                        holder.rollback().await?;
                    }
                    anyhow::Ok(())
                }
            )?;
            if commit {
                assert!(
                    matches!(&claim, Claim::Finished(result) if result == "done"),
                    "{claim:?}"
                );
            } else {
                assert!(matches!(claim, Claim::New), "{claim:?}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn a_write_whose_sql_ends_its_transaction_leaves_the_claim_open() -> anyhow::Result<()> {
        let project = database::project().await?;
        let principal =
            identity::platform_principal_id(&mut project.admin().await?, "wamn:provisioning")
                .await?;
        let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
        let holders =
            sqlx::PgPool::connect_with(wamn_postgres::connect_options(login.as_str()).await?)
                .await?;
        let mut observer = database::observer(&project.postgres, &project.database).await?;
        let identity = SessionIdentity {
            user_id: Some(principal),
            app: Some("widget".parse()?),
            ..SessionIdentity::default()
        };
        let statements = GuestStatementCache::new(1);
        let operation: CanonicalName = "fixture:widget/create@1.0.0".parse()?;
        let bytes = [0, 0xff];

        for (key, guest_sql) in [
            ("normal", &[][..]),
            ("commit", &["COMMIT"][..]),
            ("commit-and-begin", &["COMMIT", "BEGIN"][..]),
        ] {
            let request = ClaimRequest {
                operation: &operation,
                key,
                bytes: &bytes,
            };
            let mut started = false;
            let (transaction, claimed) = begin_on_connection(
                ConnectionGuard::new(holders.acquire().await?),
                &identity,
                false,
                None,
                5000,
                &statements,
                Some((&request, &mut started)),
            )
            .await?;
            assert!(claimed, "{key}");
            for sql in guest_sql {
                let rows = transaction
                    .query(
                        InvocationExecution::default(),
                        (*sql).to_owned(),
                        Vec::new(),
                        tracing::Span::none(),
                    )
                    .await?;
                rows.finished.await??;
            }
            transaction.stage_finish(&operation, key, "done".to_owned());
            let outcome = transaction
                .commit(Some(InvocationExecution::default()))
                .await;
            let open: bool = sqlx::query_scalar(
                "SELECT result IS NULL FROM platform.write_log WHERE idempotency_key = $1",
            )
            .bind(key)
            .fetch_one(&mut observer)
            .await?;
            if guest_sql.is_empty() {
                assert!(outcome.is_ok() && !open, "{key}: {outcome:?}");
            } else {
                assert!(
                    matches!(outcome, Err(CommitFailure::Uncertain(_))) && open,
                    "{key}: {outcome:?}"
                );
            }
        }
        Ok(())
    }
}
