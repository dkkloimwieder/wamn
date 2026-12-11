//! PostgreSQL storage for workflow runs.

mod queue;
mod transitions;
mod types;

use self::queue::{
    SELECT_EXHAUSTED_SQL, TERMINALIZE_EXHAUSTED_SQL, advance_lease_attempts_sql,
    grant_production_lease_sql, renew_production_lease_sql, select_production_lease_sql,
};
use self::transitions::{CHECKPOINT_SQL, TERMINALIZE_SQL, decode_terminalization};
use crate::{FailType, RunStatus};
use sqlx::postgres::PgRow as Row;
use sqlx::{Decode, Row as _, Type};
use std::time::SystemTime;
pub use types::{
    AdmittedWorkflow, CheckpointResult, Completion, CompletionResult, LeaseError, LeaseErrorType,
    LeaseRenewal, LeaseResult, LeaseTurn, RunAdmission, RunAdmitted, RunTrigger,
};
use wamn_package::canonical_name::CanonicalName;
use wamn_package::manifest::ENTITY_TABLE;

/// Run storage on a PostgreSQL connection the caller has already authorized.
#[derive(Debug)]
pub struct PostgresRunStore<'connection> {
    connection: &'connection mut sqlx::PgConnection,
}

impl<'connection> PostgresRunStore<'connection> {
    /// Borrow the connection for run storage.
    pub fn new(connection: &'connection mut sqlx::PgConnection) -> Self {
        Self { connection }
    }
}

const ADMIT_SQL: &str = "
    WITH admitted AS (
        INSERT INTO run (package_id, env, graph_id, graph_version, graph_hash,
          execution_principal_id, execution_role, trigger_source, invoked_by, invoked_by_user_id,
          idempotency_key, input_json, status, event_source_run_id, event_root_run_id, event_depth)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'running', $13, $14, $15)
        ON CONFLICT (env, package_id, graph_id, graph_version, trigger_source, idempotency_key)
          WHERE idempotency_key IS NOT NULL DO NOTHING
        RETURNING run_id
    )
    INSERT INTO run_queue (run_id, lease_owner, lease_expires_at, lease_generation)
    SELECT run_id, $16, clock_timestamp() + ($17::bigint * interval '1 millisecond'), 1
      FROM admitted
    RETURNING run_id, lease_generation";

const EXISTING_SQL: &str = "
    SELECT run_id FROM run
     WHERE package_id = $1 AND env = $2 AND graph_id = $3 AND graph_version = $4
       AND trigger_source = $5 AND idempotency_key = $6 AND input_json = $7
       AND execution_principal_id = $8 AND execution_role = $9
       AND invoked_by_user_id IS NOT DISTINCT FROM $10";

struct EventRelation {
    schema: String,
    table: String,
    oid: sqlx::postgres::types::Oid,
}

impl PostgresRunStore<'_> {
    /// Insert and lease the run atomically on an authorized transaction.
    pub async fn admit_run(
        &mut self,
        run: &RunAdmission<'_>,
        runner: &str,
        lease_ttl_ms: i64,
    ) -> Result<RunAdmitted, LeaseError> {
        let connection = &mut *self.connection;
        let input = sqlx::types::Json(run.input);
        let inserted = sqlx::query_as(ADMIT_SQL)
            .bind(run.app.as_str())
            .bind(run.env.as_str())
            .bind(run.workflow_id.as_str())
            .bind(run.workflow_version)
            .bind(run.graph_hash.to_string())
            .bind(sqlx::types::Uuid::from(*run.execution_principal_id))
            .bind(run.execution_role)
            .bind(run.trigger.as_sql())
            .bind(run.invoked_by)
            .bind(run.invoked_by_user_id.copied().map(sqlx::types::Uuid::from))
            .bind(run.idempotency_key)
            .bind(input)
            .bind(run.source_run)
            .bind(run.root_run)
            .bind(run.depth)
            .bind(runner)
            .bind(lease_ttl_ms)
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| postgres_error("admit and lease workflow run", &error))?;
        if let Some((run_id, generation)) = inserted {
            return Ok(RunAdmitted::Leased { run_id, generation });
        }
        let existing = sqlx::query_scalar(EXISTING_SQL)
            .bind(run.app.as_str())
            .bind(run.env.as_str())
            .bind(run.workflow_id.as_str())
            .bind(run.workflow_version)
            .bind(run.trigger.as_sql())
            .bind(run.idempotency_key)
            .bind(input)
            .bind(sqlx::types::Uuid::from(*run.execution_principal_id))
            .bind(run.execution_role)
            .bind(run.invoked_by_user_id.copied().map(sqlx::types::Uuid::from))
            .fetch_optional(connection)
            .await
            .map_err(|error| postgres_error("read original workflow run", &error))?;
        Ok(match existing {
            Some(run_id) => RunAdmitted::Existing { run_id },
            None => RunAdmitted::Conflict,
        })
    }

    /// Find the history actor for the CDC row when the source has a history table.
    pub async fn history_actor(
        &mut self,
        envelope: &wamn_event::Envelope,
    ) -> Result<Option<wamn_identity_protocol::PrincipalId>, LeaseError> {
        let Some(EventRelation { schema, table, oid }) = self
            .event_relation(&envelope.package_id, &envelope.entity)
            .await?
        else {
            return Ok(None);
        };
        let connection = &mut *self.connection;
        let quoted_schema = postgres_protocol::escape::escape_identifier(&schema);
        let history = format!(
            "{quoted_schema}.{}",
            postgres_protocol::escape::escape_identifier(&format!("{table}_history"))
        );
        let present: bool = sqlx::query("SELECT to_regclass($1) IS NOT NULL")
            .bind(&history)
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| postgres_error("locate event history", &error))?
            .get(0);
        if !present {
            return Ok(None);
        }
        let image = match envelope.op {
            wamn_package::RowOperation::Delete => &envelope.old,
            _ => &envelope.new,
        }
        .as_ref()
        .ok_or_else(|| {
            LeaseError::new(
                LeaseErrorType::Contract,
                "read event row key",
                "event image is absent",
            )
        })?;
        let image = serde_json::to_string(image)
            .map_err(|error| LeaseError::invalid("encode event row key", error))?;
        // History stores a full xid8. CDC carries its low 32 bits. Build the
        // primary key from the same columns and timestamp spelling as history.
        let table = format!(
            "{quoted_schema}.{}",
            postgres_protocol::escape::escape_identifier(&table)
        );
        let sql = format!(
            "WITH image AS (SELECT to_jsonb(jsonb_populate_record(NULL::{table}, $3::text::jsonb)) AS value) SELECT h.changed_by FROM {history} h WHERE h.transaction_id % 4294967296 = $1 AND h.type = $2 AND h.row_key = (SELECT jsonb_object_agg(a.attname, CASE WHEN a.atttypid = 'timestamptz'::regtype AND isfinite((image.value ->> a.attname)::timestamptz) THEN to_jsonb(to_char((image.value ->> a.attname)::timestamptz AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')) ELSE image.value -> a.attname END) FROM image, pg_index i JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey) WHERE i.indrelid = $4 AND i.indisprimary) ORDER BY h.position DESC LIMIT 1"
        );
        sqlx::query_scalar::<_, Option<sqlx::types::Uuid>>(sqlx::AssertSqlSafe(sql))
            .bind(i64::from(envelope.txid))
            .bind(envelope.op.as_str())
            .bind(&image)
            .bind(oid)
            .fetch_optional(&mut *connection)
            .await
            .map(|row| row.flatten().map(wamn_identity_protocol::PrincipalId::from))
            .map_err(|error| postgres_error("read event history actor", &error))
    }

    /// A known model can source a new workflow only while its table is published.
    pub async fn source_published(
        &mut self,
        app: &wamn_app::app_config::AppConfig,
        package: &wamn_package::PackageName,
        entity: &CanonicalName,
    ) -> Result<bool, LeaseError> {
        let Some(relation) = self.event_relation(package, entity.as_str()).await? else {
            return Ok(false);
        };
        let database: String = sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(&mut *self.connection)
            .await
            .map_err(|error| postgres_error("read the project database name", &error))?;
        let Some((_, instance)) = wamn_registry::name::project_database_identity(&database) else {
            return Ok(false);
        };
        let publication =
            wamn_registry::name::cdc_object_name(&app.org, &app.project, &app.env, &instance);
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_publication_tables
                            WHERE pubname = $1 AND schemaname = $2 AND tablename = $3)",
        )
        .bind(publication)
        .bind(relation.schema)
        .bind(relation.table)
        .fetch_one(&mut *self.connection)
        .await
        .map_err(|error| postgres_error("read data-change publication membership", &error))
    }

    async fn event_relation(
        &mut self,
        package: &wamn_package::PackageName,
        entity: &str,
    ) -> Result<Option<EventRelation>, LeaseError> {
        let connection = &mut *self.connection;
        let schemas = sqlx::query(
            "SELECT n.nspname::text FROM pg_namespace n \
             JOIN pg_class c ON c.relnamespace = n.oid \
             WHERE c.relname = $1 AND c.relkind = 'r' ORDER BY 1",
        )
        .bind(ENTITY_TABLE)
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| postgres_error("read entity map schemas", &error))?;
        for row in schemas {
            let schema: String = row.get(0);
            let quoted_schema = postgres_protocol::escape::escape_identifier(&schema);
            let sql = format!(
                "SELECT c.oid, c.relname::text FROM {quoted_schema}.{ENTITY_TABLE} m JOIN pg_class c ON c.oid = m.relation_oid WHERE m.package_id = $1 AND m.entity_id = $2 AND c.relname = m.table_name AND c.relnamespace = $3::text::regnamespace"
            );
            let Some(model) = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(package.as_str())
                .bind(entity)
                .bind(&schema)
                .fetch_optional(&mut *connection)
                .await
                .map_err(|error| postgres_error("resolve data-change model", &error))?
            else {
                continue;
            };
            return Ok(Some(EventRelation {
                schema,
                table: model.get(1),
                oid: model.get(0),
            }));
        }
        Ok(None)
    }

    /// Renew a live lease if its owner and generation match.
    pub async fn renew(
        &mut self,
        run_id: &str,
        runner: &str,
        lease_generation: i64,
        lease_ttl_ms: i64,
    ) -> Result<LeaseRenewal, LeaseError> {
        let connection = &mut *self.connection;
        validate_generation(lease_generation)?;
        validate_duration(lease_ttl_ms)?;
        let renewed = sqlx::query(renew_production_lease_sql())
            .bind(run_id)
            .bind(runner)
            .bind(lease_generation)
            .bind(lease_ttl_ms)
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| postgres_error("renew production lease", &error))?;
        Ok(if renewed.is_some() {
            LeaseRenewal::Renewed
        } else {
            LeaseRenewal::LeaseLost
        })
    }

    /// Store the terminal outcome and remove the queue entry if the lease is valid.
    pub async fn complete(
        &mut self,
        run_id: &str,
        runner: &str,
        lease_generation: i64,
        completion: &Completion,
    ) -> Result<CompletionResult, LeaseError> {
        let connection = &mut *self.connection;
        validate_generation(lease_generation)?;
        // The host supplies the completion time.
        let completed_at = SystemTime::now();
        let result_json = completion.result().to_string();
        let fail_type = completion.fail_type().map(FailType::as_sql);
        let row = sqlx::query(sqlx::AssertSqlSafe(TERMINALIZE_SQL.as_str()))
            .bind(run_id)
            .bind(runner)
            .bind(lease_generation)
            .bind(completion.status().as_sql())
            .bind(completion.terminal_reason())
            .bind(&result_json)
            .bind(fail_type)
            .bind(chrono::DateTime::<chrono::Utc>::from(completed_at))
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| postgres_error("terminalize production run", &error))?;
        decode_terminalization(&row)
    }

    /// Lease one run. The caller commits both `Leased` and `GrantRefused` turns.
    pub async fn lease_next(
        &mut self,
        runner: &str,
        app: &wamn_registry::AppName,
        env: &wamn_registry::EnvName,
        lease_ttl_ms: i64,
    ) -> Result<LeaseTurn, LeaseError> {
        let connection = &mut *self.connection;
        validate_duration(lease_ttl_ms)?;
        let select_sql = select_production_lease_sql();
        let Some(row) = sqlx::query(select_sql)
            .bind(app.as_str())
            .bind(env.as_str())
            .bind(wamn_identity_protocol::WORKFLOW_USER_NAME)
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| postgres_error("select production lease", &error))?
        else {
            return Ok(LeaseTurn::Leased(LeaseResult::Empty));
        };
        let selected = decode_selected_lease(&row)?;

        // Crash evidence advances in its own statement outside the grant's
        // subtransaction.
        let advance_sql = advance_lease_attempts_sql();
        sqlx::query(advance_sql)
            .bind(&selected.run_id)
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| postgres_error("advance crash evidence", &error))?;

        let grant_sql = grant_production_lease_sql();
        // The grant is the one abortable write left in this transaction, so it runs
        // in its own subtransaction: a database refusal rolls back to the savepoint
        // instead of the whole transaction, leaving the advance above committable.
        sqlx::raw_sql("SAVEPOINT wamn_production_grant")
            .execute(&mut *connection)
            .await
            .map(|_| ())
            .map_err(|error| postgres_error("open production lease savepoint", &error))?;
        let granted = sqlx::query(grant_sql)
            .bind(&selected.run_id)
            .bind(runner)
            .bind(lease_ttl_ms)
            .fetch_optional(&mut *connection)
            .await;
        let granted = match granted {
            Ok(granted) => granted,
            Err(error) => {
                sqlx::raw_sql("ROLLBACK TO SAVEPOINT wamn_production_grant")
                    .execute(&mut *connection)
                    .await
                    .map(|_| ())
                    .map_err(|rollback| {
                        postgres_error("roll back refused production lease", &rollback)
                    })?;
                return Ok(LeaseTurn::GrantRefused(postgres_error(
                    "grant production lease",
                    &error,
                )));
            }
        };
        let row = granted.ok_or_else(|| {
            LeaseError::new(
                LeaseErrorType::Contract,
                "grant production lease",
                "selected lease disappeared while locked",
            )
        })?;
        let lease_generation = row_value(&row, 0, "lease generation")?;
        Ok(LeaseTurn::Leased(LeaseResult::Ready {
            run_id: selected.run_id,
            input_json: selected.input_json,
            checkpoint_json: selected.checkpoint_json,
            lease_generation,
            graph_id: selected.graph_id,
            graph_version: selected.graph_version,
            workflow: selected.workflow,
        }))
    }

    /// Fail and dequeue one expired run whose retry budget is spent.
    pub async fn reap_exhausted(
        &mut self,
        app: &wamn_registry::AppName,
        env: &wamn_registry::EnvName,
    ) -> Result<(), LeaseError> {
        let connection = &mut *self.connection;
        let Some(row) = sqlx::query(sqlx::AssertSqlSafe(SELECT_EXHAUSTED_SQL.as_str()))
            .bind(app.as_str())
            .bind(env.as_str())
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| postgres_error("select exhausted run", &error))?
        else {
            return Ok(());
        };
        let run_id: String = row_value(&row, 0, "exhausted run id")?;
        let graph_id = graph_id_value(&row, 1, "exhausted graph id")?;
        let graph_version: i32 = row_value(&row, 2, "exhausted graph version")?;
        let body = serde_json::json!({
            "error": {
                "code": RunStatus::InfrastructureFailure.as_sql(),
                "graph-id": graph_id.as_str(),
                "graph-version": graph_version,
                "run-id": run_id,
            },
        })
        .to_string();
        // The host supplies the failure time.
        let reaped_at = SystemTime::now();
        let row = sqlx::query(sqlx::AssertSqlSafe(TERMINALIZE_EXHAUSTED_SQL.as_str()))
            .bind(&run_id)
            .bind(&body)
            .bind(chrono::DateTime::<chrono::Utc>::from(reaped_at))
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| postgres_error("terminalize exhausted run", &error))?
            .ok_or_else(|| {
                LeaseError::new(
                    LeaseErrorType::Contract,
                    "terminalize exhausted run",
                    "selected run or queue row disappeared while locked",
                )
            })?;
        let status: String = row_value(&row, 0, "exhausted terminal status")?;
        if status != RunStatus::InfrastructureFailure.as_sql() {
            return Err(LeaseError::new(
                LeaseErrorType::Contract,
                "terminalize exhausted run",
                format!("unexpected status {status:?}"),
            ));
        }
        Ok(())
    }

    /// Record the Response checkpoint if the lease is valid and the state agrees.
    pub async fn checkpoint(
        &mut self,
        run_id: &str,
        runner: &str,
        lease_generation: i64,
        state: &serde_json::Value,
    ) -> Result<CheckpointResult, LeaseError> {
        let connection = &mut *self.connection;
        validate_generation(lease_generation)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(CHECKPOINT_SQL.as_str()))
            .bind(run_id)
            .bind(runner)
            .bind(lease_generation)
            .bind(state.to_string())
            .fetch_one(connection)
            .await
            .map_err(|error| postgres_error("store Response checkpoint", &error))?;
        let code: String = row_value(&row, 0, "Response checkpoint stored")?;
        match code.as_str() {
            "recorded" => Ok(CheckpointResult::Recorded),
            "run-terminal" => Ok(CheckpointResult::AlreadyTerminal),
            "lease-lost" => Ok(CheckpointResult::LeaseLost),
            "not-found" => Ok(CheckpointResult::NotFound),
            "checkpoint-differs" => Ok(CheckpointResult::CheckpointDiffers),
            _ => Err(LeaseError::contract(
                "decode Response checkpoint",
                format!("unknown result {code:?}"),
            )),
        }
    }

    /// Check that the host still owns the unexpired lease before dispatching a node.
    pub async fn lease_remaining_ms(
        &mut self,
        run: &str,
        runner: &str,
        generation: i64,
    ) -> Result<Option<i64>, LeaseError> {
        let connection = &mut *self.connection;
        sqlx::query_scalar(
            "SELECT floor(extract(epoch FROM (lease_expires_at - clock_timestamp())) * 1000)::bigint
           FROM run_queue WHERE run_id = $1 AND lease_owner = $2 AND lease_generation = $3
            AND lease_expires_at > clock_timestamp()",
        )
        .bind(run)
        .bind(runner)
        .bind(generation)
        .fetch_optional(connection)
        .await
        .map_err(|error| postgres_error("check workflow node lease", &error))
    }
}

#[derive(Debug)]
struct SelectedLease {
    run_id: String,
    input_json: String,
    checkpoint_json: Option<String>,
    graph_id: CanonicalName,
    graph_version: i32,
    workflow: Box<AdmittedWorkflow>,
}

fn decode_selected_lease(row: &Row) -> Result<SelectedLease, LeaseError> {
    let graph_id = graph_id_value(row, 2, "graph id")?;
    let graph_version = row_value(row, 3, "graph version")?;
    let run_id: String = row_value(row, 0, "run id")?;
    let graph_hash = row_value::<&str>(row, 4, "graph hash")?
        .parse()
        .map_err(|error| LeaseError::invalid("decode production lease graph hash", error))?;
    let principal = row_value::<sqlx::types::Uuid>(row, 5, "execution principal")?;
    let mut workflow = AdmittedWorkflow {
        graph_hash,
        execution_principal_id: wamn_identity_protocol::PrincipalId::from(principal),
        execution_role: row_value(row, 6, "execution role")?,
        is_workflow_user: row_value(row, 10, "workflow principal match")?,
        causation: None,
    };
    let root: Option<String> = row_value(row, 8, "event root")?;
    let depth: Option<i32> = row_value(row, 9, "event depth")?;
    if let (Some(root), Some(depth)) = (root, depth) {
        workflow.causation = Some(wamn_event::Causation {
            run: run_id.clone(),
            root,
            depth: u32::try_from(depth)
                .map_err(|error| LeaseError::invalid("decode event depth", error))?,
        });
    }
    Ok(SelectedLease {
        run_id,
        input_json: row_value(row, 1, "input")?,
        checkpoint_json: row_value(row, 7, "response checkpoint")?,
        graph_id,
        graph_version,
        workflow: Box::new(workflow),
    })
}

fn row_value<'value, T>(
    row: &'value Row,
    index: usize,
    field: &'static str,
) -> Result<T, LeaseError>
where
    T: Decode<'value, sqlx::Postgres> + Type<sqlx::Postgres>,
{
    row.try_get(index)
        .map_err(|error| decode_row_error(field, &error))
}

fn graph_id_value(
    row: &Row,
    index: usize,
    field: &'static str,
) -> Result<CanonicalName, LeaseError> {
    CanonicalName::try_from(row_value::<String>(row, index, field)?).map_err(|source| {
        decode_row_error(
            field,
            &sqlx::Error::ColumnDecode {
                index: index.to_string(),
                source: Box::new(source),
            },
        )
    })
}

fn decode_row_error(field: &str, error: &sqlx::Error) -> LeaseError {
    LeaseError::new(
        LeaseErrorType::Contract,
        "decode production lease row",
        format!("{field}: {error}"),
    )
}

/// Preserve the database message and constraint, without row-bearing DETAIL or HINT.
/// Run rows contain application inputs, results, and invocation context.
pub fn postgres_error(operation: &'static str, error: &sqlx::Error) -> LeaseError {
    LeaseError::new(
        LeaseErrorType::Storage,
        operation,
        wamn_postgres::postgres_error_detail(error),
    )
}

pub(super) fn executor_open_error(error: wamn_postgres::ExecutorOpenError) -> LeaseError {
    let (operation, source) = error.into_parts();
    LeaseError::storage(operation, source)
}

pub(super) fn executor_commit_error(error: &sqlx::Error) -> LeaseError {
    postgres_error("commit executor transaction", error)
}

fn invalid_parameters(detail: &'static str) -> LeaseError {
    LeaseError::new(
        LeaseErrorType::Contract,
        "validate lease parameters",
        detail,
    )
}
fn validate_generation(generation: i64) -> Result<(), LeaseError> {
    if generation <= 0 {
        return Err(invalid_parameters("lease generation must be positive"));
    }
    Ok(())
}
fn validate_duration(duration_ms: i64) -> Result<(), LeaseError> {
    if duration_ms <= 0 {
        return Err(invalid_parameters("lease duration must be positive"));
    }
    Ok(())
}
