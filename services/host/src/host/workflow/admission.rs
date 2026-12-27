//! Admit UTC schedule ticks and verified data changes on the project platform login.

use super::{
    Authority, BoundService, LEASE_MS, LEASE_TTL, Refusal, SharedCtx, WasmResult, Workflow,
    Workload, delivery, service, storage_error, wit_run,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::time::Instant;
use wamn_event::SourceEvent;
use wamn_identity_protocol::PrincipalId;
use wamn_plugin::operation_sql::executor_write;
use wamn_plugin::run_store::{
    CheckpointResult, Completion, CompletionResult, LeaseError, LeaseErrorType, LeaseRenewal,
    LeaseResult, LeaseTurn, PostgresRunStore, RunAdmission, RunAdmitted, RunTrigger,
};
use wamn_plugin::workflow::admission::{self as stored, Definition};
use wamn_postgres::WamnPostgres;
use wamn_registry::ProjectId;
use wash_runtime::wasmtime::component::Accessor;

use crate::host::commands::WorkloadDrain;

pub(super) fn wit_definition(definition: Definition) -> wit_run::Workflow {
    wit_run::Workflow {
        id: definition.id.into(),
        version: definition.version.unsigned_abs(),
        graph_json: definition.graph,
    }
}

pub(super) struct Delivery<'a> {
    pub trigger: RunTrigger,
    pub principal: PrincipalId,
    pub is_workflow_user: bool,
    pub role: &'a str,
    pub invoked_by: &'a str,
    pub invoker: Option<&'a PrincipalId>,
    pub key: &'a str,
    pub input: &'a Value,
    pub depth: Option<u32>,
}

pub(super) struct Admitted {
    pub(super) authority: Authority,
    definition: Definition,
    input_json: String,
    checkpoint_json: Option<String>,
}

impl Admitted {
    pub(super) fn issue(self, workload: &Workload) -> wit_run::LeasedRun {
        let id = self.authority.delivery.clone();
        let authority = workload.create_authority(Arc::new(self.authority));
        wit_run::LeasedRun {
            id,
            authority,
            definition: wit_definition(self.definition),
            input_json: self.input_json,
            checkpoint_json: self.checkpoint_json,
        }
    }
}

pub(super) enum Admission {
    Leased(Box<Admitted>),
    Existing(String),
    Conflict,
}

impl Admission {
    fn winner(self) -> Result<Option<Admitted>, LeaseError> {
        match self {
            Self::Leased(run) => Ok(Some(*run)),
            Self::Existing(_) => Ok(None),
            Self::Conflict => Err(LeaseError::contract(
                "admit workflow",
                "idempotency conflict",
            )),
        }
    }
}

pub(super) async fn admit(
    app: &wamn_app::app_config::AppConfig,
    runner: &str,
    connection: &mut sqlx::PgConnection,
    definition: Definition,
    delivery: Delivery<'_>,
) -> Result<Admission, LeaseError> {
    let depth = delivery.depth;
    let stored_depth = depth
        .map(i32::try_from)
        .transpose()
        .map_err(|error| LeaseError::invalid("convert workflow depth", error))?;
    let run = PostgresRunStore::new(connection)
        .admit_run(
            &RunAdmission {
                app: &app.app,
                env: &app.env,
                workflow_id: &definition.id,
                workflow_version: definition.version,
                graph_hash: &definition.hash,
                execution_principal_id: &delivery.principal,
                execution_role: delivery.role,
                trigger: delivery.trigger,
                invoked_by: delivery.invoked_by,
                invoked_by_user_id: delivery.invoker,
                idempotency_key: delivery.key,
                input: delivery.input,
                depth: stored_depth,
            },
            runner,
            LEASE_MS,
        )
        .await?;
    match run {
        RunAdmitted::Existing { run_id } => Ok(Admission::Existing(run_id)),
        RunAdmitted::Conflict => Ok(Admission::Conflict),
        RunAdmitted::Leased { run_id, generation } => Ok(Admission::Leased(Box::new(Admitted {
            authority: Authority {
                delivery: run_id,
                workflow_id: definition.id.clone(),
                version: definition.version.unsigned_abs(),
                hash: definition.hash,
                principal: delivery.principal,
                is_workflow_user: delivery.is_workflow_user,
                role: String::from(delivery.role),
                generation: Some(generation),
                request_deadline: None,
                responded: AtomicBool::new(false),
                depth: depth.unwrap_or_default(),
            },
            definition,
            input_json: delivery.input.to_string(),
            checkpoint_json: None,
        }))),
    }
}

#[derive(Debug)]
enum AdmissionFailure {
    Draining,
    Storage(LeaseError),
}

impl From<LeaseError> for AdmissionFailure {
    fn from(error: LeaseError) -> Self {
        Self::Storage(error)
    }
}

#[derive(Debug)]
struct AdmissionError<'a> {
    operation: &'static str,
    project: &'a ProjectId,
    failure: AdmissionFailure,
}

impl std::fmt::Display for AdmissionError<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} for project {}: ",
            self.operation, self.project
        )?;
        match &self.failure {
            AdmissionFailure::Draining => formatter.write_str("host is draining"),
            AdmissionFailure::Storage(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for AdmissionError<'_> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.failure {
            AdmissionFailure::Draining => None,
            AdmissionFailure::Storage(error) => Some(error),
        }
    }
}

impl From<AdmissionError<'_>> for Refusal {
    fn from(error: AdmissionError<'_>) -> Self {
        if matches!(error.failure, AdmissionFailure::Storage(_)) {
            tracing::warn!(%error, "workflow persistence failed");
        }
        Self::Unavailable
    }
}

async fn admission_write<'a, T>(
    database: &WamnPostgres,
    drain: &WorkloadDrain,
    project: &'a ProjectId,
    operation: &'static str,
    write: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<T, LeaseError>,
) -> Result<T, AdmissionError<'a>> {
    let mut commit = None;
    let result = executor_write(database, project, async |connection| {
        if drain.is_draining() {
            return Err(AdmissionFailure::Draining);
        }
        let result = write(connection).await?;
        commit = Some(drain.admit_commit().ok_or(AdmissionFailure::Draining)?);
        Ok(result)
    })
    .await;
    drop(commit);
    result.map_err(|failure| AdmissionError {
        operation,
        project,
        failure,
    })
}

async fn data_change(
    database: &WamnPostgres,
    drain: &WorkloadDrain,
    app: &wamn_app::app_config::AppConfig,
    runner: &str,
    message: &wit_run::DataChange,
) -> Result<Option<Admitted>, delivery::Failure> {
    use delivery::Failure;
    let invalid = |reason: &str| Refusal::InvalidInput(reason.into());
    if message.stream_sequence == 0 {
        return Err(invalid("invalid stream sequence").into());
    }
    let (event, source_id) =
        delivery::verify(app, &message.body, &message.subject, &message.message_ids)?;
    let SourceEvent::Cdc(envelope) = &event;
    let write = async |connection: &mut sqlx::PgConnection| {
        let row = stored::data_change(connection, app, &message.workflow_id, envelope).await?;
        let Some(row) = row else { return Ok(None) };
        let (definition, principal) = row.definition()?;
        let role = row.role()?;
        admit(
            app,
            runner,
            connection,
            definition,
            Delivery {
                trigger: RunTrigger::DataChange,
                invoked_by: &format!("event:{}", source_id.as_str()),
                principal,
                is_workflow_user: true,
                role,
                invoker: envelope.actor.as_ref(),
                key: source_id.as_str(),
                input: &serde_json::to_value(&event).map_err(|_| {
                    LeaseError::contract("encode data change", "invalid JSON value")
                })?,
                depth: Some(envelope.depth + 1),
            },
        )
        .await
        .map(Some)
    };
    let result = admission_write(database, drain, &app.project, "admit data change", write)
        .await
        .map_err(|error| match &error.failure {
            AdmissionFailure::Draining => {
                Failure::Handler(wamn_plugin::HandlerFailureType::Stopping.into())
            }
            AdmissionFailure::Storage(source) => Failure::Admission(
                match source.type_ {
                    LeaseErrorType::Contract => invalid("invalid stored workflow contract"),
                    LeaseErrorType::Storage => Refusal::Unavailable,
                },
                Some(source.into()),
            ),
        })?;
    match result {
        Some(Admission::Leased(run)) => Ok(Some(*run)),
        Some(Admission::Conflict) => Err(Refusal::IdempotencyConflict.into()),
        Some(Admission::Existing(_)) | None => Ok(None),
    }
}

impl Workflow {
    async fn schedules(
        &self,
        workload: &Workload,
        due: DateTime<Utc>,
    ) -> Result<Vec<wit_run::LeasedRun>, Refusal> {
        let key = due.to_rfc3339_opts(SecondsFormat::Secs, true);
        let input = serde_json::json!({ "due": &key });
        let app = &workload.app;
        let write = async |connection: &mut sqlx::PgConnection| {
            let rows = stored::schedules(connection, app).await?;
            let mut admitted = Vec::new();
            for row in rows {
                let schedule = row.schedule()?;
                if !wamn_workflow_graph::schedule::is_due(schedule, due.naive_utc())
                    .map_err(|error| LeaseError::invalid("match workflow schedule", error))?
                {
                    continue;
                }
                let (definition, principal) = row.definition()?;
                let role = row.role()?;
                if let Some(run) = admit(
                    app,
                    &workload.runner,
                    connection,
                    definition,
                    Delivery {
                        trigger: RunTrigger::Schedule,
                        invoked_by: "schedule",
                        principal,
                        is_workflow_user: true,
                        role,
                        invoker: None,
                        key: &key,
                        input: &input,
                        depth: None,
                    },
                )
                .await?
                .winner()?
                {
                    admitted.push(run);
                }
            }
            Ok(admitted)
        };
        let admitted = admission_write(
            &self.database,
            &self.drain,
            &app.project,
            "admit schedules",
            write,
        )
        .await?;
        Ok(admitted
            .into_iter()
            .map(|run| run.issue(workload))
            .collect())
    }

    async fn consumers(
        &self,
        workload: &Workload,
    ) -> Result<Vec<wit_run::DataChangeConsumer>, Refusal> {
        let app = &workload.app;
        let workflows = self
            .database
            .executor_read(&app.project, async |connection| {
                Ok(stored::consumer_workflows(connection, app).await?)
            })
            .await
            .map_err(|error| {
                tracing::warn!(%error, "read enabled data-change consumers");
                Refusal::Unavailable
            })?;
        let stream = wamn_registry::name::stream_name(&app.org, &app.project, &app.env);
        Ok(workflows
            .into_iter()
            .map(|id| wit_run::DataChangeConsumer {
                consumer: wamn_registry::resource_names::workflow_event_consumer(&app.app, &id),
                workflow_id: id.into(),
                stream: stream.clone(),
            })
            .collect())
    }

    async fn take(&self, workload: &Workload) -> Result<Option<wit_run::LeasedRun>, Refusal> {
        let app = &workload.app;
        let write = async |connection: &mut sqlx::PgConnection| {
            let mut runs = PostgresRunStore::new(connection);
            runs.reap_exhausted(&app.app, &app.env).await?;
            let turn = runs
                .lease_next(&workload.runner, &app.app, &app.env, LEASE_MS)
                .await?;
            let outcome = match turn {
                LeaseTurn::GrantRefused(error) => return Ok(Err(error)),
                LeaseTurn::Leased(LeaseResult::Empty) => return Ok(Ok(None)),
                LeaseTurn::Leased(outcome) => outcome,
            };
            let LeaseResult::Ready {
                run_id,
                input_json,
                checkpoint_json,
                lease_generation,
                graph_id,
                graph_version,
                workflow,
            } = outcome
            else {
                return Ok(Ok(None));
            };
            let graph = stored::leased_graph(
                connection,
                app,
                &graph_id,
                graph_version,
                &workflow.graph_hash,
            )
            .await?;
            Ok(Ok(Some(Admitted {
                definition: Definition {
                    id: graph_id.clone(),
                    version: graph_version,
                    graph,
                    hash: workflow.graph_hash,
                    role: None,
                },
                authority: Authority {
                    delivery: run_id,
                    workflow_id: graph_id,
                    version: graph_version.unsigned_abs(),
                    hash: workflow.graph_hash,
                    principal: workflow.execution_principal_id,
                    is_workflow_user: workflow.is_workflow_user,
                    role: workflow.execution_role,
                    generation: Some(lease_generation),
                    request_deadline: None,
                    responded: AtomicBool::new(false),
                    depth: workflow.depth,
                },
                input_json,
                checkpoint_json,
            })))
        };
        let result = admission_write(
            &self.database,
            &self.drain,
            &app.project,
            "recover workflow lease",
            write,
        )
        .await?
        .map_err(|error| storage_error(&error))?;
        Ok(result.map(|run| run.issue(workload)))
    }
}

fn completion(outcome: wit_run::Completion) -> Result<Completion, serde_json::Error> {
    use wamn_plugin::FailType;
    use wit_run::FailureType;
    Ok(match outcome {
        wit_run::Completion::Completed(result) => {
            Completion::completed(serde_json::from_str(&result)?)
        }
        wit_run::Completion::Failed(failure) => {
            let failure_type = match failure.failure_type {
                FailureType::Terminal => FailType::Terminal,
                FailureType::RetryExhausted => FailType::RetryExhausted,
                FailureType::InvalidInput => FailType::InvalidInput,
                FailureType::RunawayBudget => FailType::RunawayBudget,
                FailureType::UnresolvableName => FailType::UnresolvableName,
                FailureType::ForeignRevision => FailType::ForeignRevision,
            };
            Completion::failed(serde_json::from_str(&failure.result_json)?, failure_type)
        }
    })
}

impl wit_run::Host for wash_runtime::engine::ctx::ActiveCtx<'_> {}

impl<T: Send + 'static> wit_run::HostWithStore<T> for SharedCtx {
    async fn admit_schedules(
        accessor: &Accessor<T, Self>,
        unix_seconds: i64,
    ) -> WasmResult<Result<Vec<wit_run::LeasedRun>, Refusal>> {
        let Some(due) = unix_seconds
            .checked_sub(unix_seconds.rem_euclid(60))
            .and_then(|seconds| DateTime::<Utc>::from_timestamp(seconds, 0))
        else {
            return Ok(Err(Refusal::InvalidInput("invalid schedule time".into())));
        };
        let (plugin, workload) = match service(accessor)? {
            Ok(service) => service,
            Err(error) => return Ok(Err(error)),
        };
        if plugin.drain.is_draining() {
            return Ok(Err(Refusal::Unavailable));
        }
        Ok(plugin.schedules(&workload, due).await)
    }

    async fn data_change_consumers(
        accessor: &Accessor<T, Self>,
    ) -> WasmResult<Result<Vec<wit_run::DataChangeConsumer>, Refusal>> {
        let (plugin, workload) = match service(accessor)? {
            Ok(service) => service,
            Err(error) => return Ok(Err(error)),
        };
        if plugin.drain.is_draining() {
            return Ok(Ok(Vec::new()));
        }
        Ok(plugin.consumers(&workload).await)
    }

    async fn admit_data_change(
        accessor: &Accessor<T, Self>,
        message: wit_run::DataChange,
    ) -> WasmResult<Result<Option<wit_run::LeasedRun>, wit_run::Rejection>> {
        let reject = |failure| {
            delivery::reject(
                message.delivery_count,
                &failure,
                &message.workflow_id,
                &message.subject,
                &message.message_ids,
            )
        };
        let (plugin, workload) = match delivery::start(message.delivery_count, service(accessor)?) {
            Ok(service) => service,
            Err(error) => return Ok(Err(reject(error))),
        };
        Ok(data_change(
            &plugin.database,
            &plugin.drain,
            &workload.app,
            &workload.runner,
            &message,
        )
        .await
        .map(|run| run.map(|run| run.issue(&workload)))
        .map_err(reject))
    }

    async fn handler_consumers(
        accessor: &Accessor<T, Self>,
    ) -> WasmResult<Result<Vec<wit_run::HandlerConsumer>, Refusal>> {
        let (plugin, workload) = match service(accessor)? {
            Ok(service) => service,
            Err(error) => return Ok(Err(error)),
        };
        Ok(Ok(plugin.handler_consumers(&workload).await))
    }

    async fn handle_event(
        accessor: &Accessor<T, Self>,
        message: wit_run::HandlerMessage,
    ) -> WasmResult<Result<(), wit_run::Rejection>> {
        let headers = delivery::Headers::from(message.headers);
        let reject = |target: &str, failure| {
            delivery::reject(
                message.delivery_count,
                &failure,
                target,
                &message.subject,
                &headers.message_ids,
            )
        };
        let (plugin, workload) = match delivery::start(message.delivery_count, service(accessor)?) {
            Ok(service) => service,
            Err(error) => return Ok(Err(reject(&message.consumer, error))),
        };
        let Some(subscription) =
            super::handler::subscriptions(&workload.app).find(|item| item.name == message.consumer)
        else {
            return Ok(Err(reject(
                &message.consumer,
                Refusal::InvalidInput("unknown handler consumer".into()).into(),
            )));
        };
        Ok(plugin
            .handle_event(
                &workload,
                &subscription,
                &message.subject,
                &headers,
                message.body,
            )
            .await
            .map_err(|failure| reject(subscription.operation.as_str(), failure)))
    }

    async fn take_expired(
        accessor: &Accessor<T, Self>,
    ) -> WasmResult<Result<Option<wit_run::LeasedRun>, Refusal>> {
        let (plugin, workload) = match service(accessor)? {
            Ok(service) => service,
            Err(error) => return Ok(Err(error)),
        };
        if plugin.drain.is_draining() {
            return Ok(Err(Refusal::Unavailable));
        }
        Ok(plugin.take(&workload).await)
    }

    async fn renew(
        accessor: &Accessor<T, Self>,
        handle: String,
    ) -> WasmResult<Result<(), Refusal>> {
        let service = service(accessor)?;
        Ok(async {
            let (plugin, workload, authority, generation) = lease(service, &handle)?;
            let outcome = executor_write(
                &plugin.database,
                &workload.app.project,
                async |connection| {
                    PostgresRunStore::new(connection)
                        .renew(&authority.delivery, &workload.runner, generation, LEASE_MS)
                        .await
                },
            )
            .await
            .map_err(|error| storage_error(&error))?;
            if outcome != LeaseRenewal::Renewed {
                workload.remove_authority(&handle);
                return Err(Refusal::LeaseLost);
            }
            if let Some(entry) = workload
                .authorities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(&handle)
            {
                entry.expires = Instant::now() + LEASE_TTL;
            }
            Ok(())
        }
        .await)
    }

    async fn checkpoint(
        accessor: &Accessor<T, Self>,
        handle: String,
        state_json: String,
    ) -> WasmResult<Result<(), Refusal>> {
        let service = service(accessor)?;
        Ok(async {
            let (plugin, workload, authority, generation) = lease(service, &handle)?;
            let state = serde_json::from_str(&state_json)
                .map_err(|_| Refusal::InvalidInput("invalid checkpoint JSON".into()))?;
            let result = executor_write(
                &plugin.database,
                &workload.app.project,
                async |connection| {
                    PostgresRunStore::new(connection)
                        .checkpoint(&authority.delivery, &workload.runner, generation, &state)
                        .await
                },
            )
            .await
            .map_err(|error| storage_error(&error))?;
            match result {
                CheckpointResult::Recorded => {
                    authority.responded.store(true, Ordering::Release);
                    Ok(())
                }
                CheckpointResult::AlreadyTerminal => Err(Refusal::InvalidAuthority),
                CheckpointResult::LeaseLost | CheckpointResult::NotFound => Err(Refusal::LeaseLost),
                CheckpointResult::CheckpointDiffers => Err(Refusal::InvalidInput(
                    "checkpoint differs from stored state".into(),
                )),
            }
        }
        .await)
    }

    async fn finish(
        accessor: &Accessor<T, Self>,
        handle: String,
        outcome: wit_run::Completion,
    ) -> WasmResult<Result<(), Refusal>> {
        let service = service(accessor)?;
        Ok(async {
            let (plugin, workload, authority, generation) = lease(service, &handle)?;
            let outcome = completion(outcome)
                .map_err(|_| Refusal::InvalidInput("invalid result JSON".into()))?;
            let finished = executor_write(
                &plugin.database,
                &workload.app.project,
                async |connection| {
                    PostgresRunStore::new(connection)
                        .complete(&authority.delivery, &workload.runner, generation, &outcome)
                        .await
                },
            )
            .await
            .map_err(|error| storage_error(&error))?;
            workload.remove_authority(&handle);
            match finished {
                CompletionResult::Terminalized | CompletionResult::AlreadyTerminal(_) => Ok(()),
                CompletionResult::LeaseLost | CompletionResult::NotFound => Err(Refusal::LeaseLost),
            }
        }
        .await)
    }
}

type LeasedAuthority = (Arc<Workflow>, Arc<Workload>, Arc<Authority>, i64);

fn lease(service: BoundService, handle: &str) -> Result<LeasedAuthority, Refusal> {
    let (plugin, workload) = service?;
    let authority = workload.authority(handle)?;
    let generation = authority.generation.ok_or(Refusal::InvalidAuthority)?;
    Ok((plugin, workload, authority, generation))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use wamn_identity_protocol::{AuthorityClass, workload_role::WorkloadRoleFamily};
    use wamn_postgres::{ClassCredentials, ProjectConfig, StaticCredentialProvider};
    use wamn_test_infrastructure::{database, identity};

    fn admission_pool(
        database: &database::Project,
        project: &ProjectId,
    ) -> anyhow::Result<WamnPostgres> {
        let config = ProjectConfig {
            credentials: ClassCredentials::default().with_class(
                AuthorityClass::Platform,
                database.login_url(WorkloadRoleFamily::Platform.login_name())?,
            ),
            guest_pool_max_size: 1,
            platform_pool_max_size: 1,
            wait_timeout_ms: 5_000,
            statement_timeout_ms: 5_000,
        };
        Ok(WamnPostgres::with_provider(Arc::new(
            StaticCredentialProvider::new([(project.clone(), config)].into()),
        )))
    }

    pub(in super::super) fn event_app() -> anyhow::Result<wamn_app::app_config::AppConfig> {
        Ok(wamn_app::app_config::AppConfig {
            org: "acme".parse()?,
            project: "billing".parse()?,
            env: "dev".parse()?,
            app: "fixture".parse()?,
            components: vec![],
            connections: vec![],
            grant_cache_seconds: 0,
            screen_topics: std::collections::BTreeMap::new(),
        })
    }

    fn change(event: &Value) -> serde_json::Result<wit_run::DataChange> {
        Ok(wit_run::DataChange {
            workflow_id: "orders".into(),
            subject: "evt.acme.dev.billing.shop.orders.insert".into(),
            body: serde_json::to_vec(event)?,
            message_ids: vec!["cdc:billing:dev:1:1:42:0".into()],
            stream_sequence: 1,
            delivery_count: 1,
        })
    }

    fn refusal(failure: delivery::Failure) -> Refusal {
        match failure {
            delivery::Failure::Admission(refusal, _) => refusal,
            delivery::Failure::Handler(failure) => panic!("expected a refusal: {failure:?}"),
        }
    }

    /// Enable the workflow that `change` selects and return its author.
    async fn enable_workflow(
        pools: &WamnPostgres,
        project: &ProjectId,
    ) -> anyhow::Result<PrincipalId> {
        let (mut platform, _) = pools.checkout_platform(project).await?;
        let actor = identity::platform_principal_id(&mut platform, "wamn:executor").await?;
        let mut transaction =
            identity::transaction(&mut platform, &actor, "admin:seed-workflow").await?;
        sqlx::query(
            "INSERT INTO catalog.workflow
            (env, app, workflow_id, version, graph_json, graph_hash, trigger, source_package,
             entity, ops, enable_lsn, execution_type, execution_role, enabled, created_by)
            VALUES ('dev','fixture','orders',1,'{}',$1,'data_change','shop','orders',
                    ARRAY['insert'],'0/0','role','fixture',true,$2)",
        )
        .bind(wamn_digest::bytes_sha256(b"{}").to_string())
        .bind(uuid::Uuid::from(actor))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(actor)
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn first_change_after_enable_reaches_the_workflow() -> anyhow::Result<()> {
        use super::super::{broker, lifecycle};
        use anyhow::Context as _;
        use futures_util::StreamExt as _;
        use wamn_event::reader::EventPublisher as _;
        use wamn_routes::host_wire::WorkflowDisableRequest;

        let database = database::project().await?;
        let app = event_app()?;
        let pools = admission_pool(&database, &app.project)?;
        let actor = enable_workflow(&pools, &app.project).await?;
        let version = WorkflowDisableRequest {
            workflow_id: "orders".parse()?,
            version: 1,
        };
        let enable = wamn_routes::HostOperation::WorkflowEnable;
        let (_, attachment) = enable
            .set()
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == enable)
            .context("missing workflow enable route")?;
        let (mut session, identity) = wamn_plugin::operation_sql::prepare_administration(
            &pools,
            &app.project,
            &actor,
            &attachment.operation.clone().into(),
        )
        .await?;
        let connection = session.connection();
        wamn_plugin::operation_sql::run_administration_transaction(
            connection,
            &identity,
            async |connection| {
                wamn_plugin::workflow::disable_version(connection, &app, &version.workflow_id, 1)
                    .await
            },
        )
        .await??;
        let (_server, js) = broker::handlers::nats().await?;
        let target =
            wamn_registry::Triple::new(app.org.clone(), app.env.clone(), app.project.clone());
        let stream = js
            .create_stream(wamn_broker::events::source_stream_config(
                &target,
                std::num::NonZeroU32::MIN,
                None,
            ))
            .await?;
        let name =
            wamn_registry::resource_names::workflow_event_consumer(&app.app, &version.workflow_id);
        let consumer = broker::test_consumer(
            js.clone(),
            stream.cached_info().config.name.clone(),
            name.clone(),
        );
        let subject = "evt.acme.dev.billing.shop.orders.insert";
        let mut admin = database.admin().await?;
        sqlx::query("CREATE TABLE orders(id integer)")
            .execute(&mut admin)
            .await?;
        assert!(
            lifecycle::commit_enable(
                connection,
                &identity,
                &app,
                &version,
                Some((consumer, vec![subject.into()], false))
            )
            .await?
            .is_ok()
        );
        let row: Value =
            sqlx::query_scalar("INSERT INTO orders VALUES (7) RETURNING to_jsonb(orders)")
                .fetch_one(&mut admin)
                .await?;
        let lsn: i64 = sqlx::query_scalar("SELECT (pg_current_wal_lsn() - '0/0'::pg_lsn)::bigint")
            .fetch_one(&mut admin)
            .await?;
        session.repool();
        let position = wamn_event::CdcIdentity {
            system_id: 1,
            timeline: 1,
            commit_lsn: lsn.try_into()?,
            row_ordinal: 0,
        };
        let event = serde_json::json!({
            "type":"cdc", "op":"insert", "key":row, "new":row,
            "package_id":"shop", "entity":"orders", "table":"orders",
            "identity":position, "txid":7, "commit_ts":"2026-08-15T12:00:00Z", "actor":actor, "depth":0
        });
        wamn_broker::publisher::JetStreamPublisher::new(js.client())
            .publish(
                subject,
                &wamn_event::msg_id(&app.project, &app.env, &position),
                &[],
                &serde_json::to_vec(&event)?.into(),
            )
            .await?;
        let pull: async_nats::jetstream::consumer::PullConsumer = stream
            .get_consumer(&name)
            .await
            .map_err(anyhow::Error::from_boxed)?;
        let message = pull
            .fetch()
            .max_messages(1)
            .messages()
            .await?
            .next()
            .await
            .context("missing change after enable")?
            .map_err(anyhow::Error::from_boxed)?;
        let delivery = wit_run::DataChange {
            workflow_id: "orders".into(),
            subject: message.subject.to_string(),
            message_ids: vec![
                message
                    .headers
                    .as_ref()
                    .and_then(|h| h.get("Nats-Msg-Id"))
                    .context("missing message ID")?
                    .to_string(),
            ],
            stream_sequence: message
                .info()
                .map_err(anyhow::Error::from_boxed)?
                .stream_sequence,
            body: message.payload.to_vec(),
            delivery_count: 1,
        };
        assert!(matches!(
            data_change(&pools, &WorkloadDrain::default(), &app, "pod", &delivery).await,
            Ok(Some(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn permanent_refusals_precede_storage_access() -> anyhow::Result<()> {
        let app = event_app()?;
        let unavailable =
            WamnPostgres::with_provider(Arc::new(StaticCredentialProvider::default()));
        let drain = WorkloadDrain::default();
        let deliver = async |message: &wit_run::DataChange| {
            data_change(&unavailable, &drain, &app, "pod", message)
                .await
                .map_err(refusal)
        };
        let mut event = serde_json::json!({
            "type":"cdc", "op":"insert", "new":{"id":7},
            "package_id":"shop", "entity":"orders", "table":"orders",
            "identity":{"system_id":1,"timeline":1,"commit_lsn":42,"row_ordinal":0},
            "txid":7, "commit_ts":"2026-08-15T12:00:00Z"
        });
        assert!(matches!(
            deliver(&change(&event)?).await,
            Err(Refusal::InvalidInput(_))
        ));
        event["key"] = serde_json::json!({"id":7});
        event["depth"] = 16.into();
        assert!(matches!(
            deliver(&change(&event)?).await,
            Err(Refusal::InvalidInput(_))
        ));
        event["depth"] = 15.into();
        let mut message = change(&event)?;
        assert!(matches!(deliver(&message).await, Err(Refusal::Unavailable)));
        message.subject = "evt.acme.dev.billing.other.orders.insert".into();
        assert!(matches!(
            deliver(&message).await,
            Err(Refusal::InvalidInput(_))
        ));
        let mut message = change(&event)?;
        message.message_ids = vec!["wrong".into()];
        assert!(matches!(
            deliver(&message).await,
            Err(Refusal::InvalidInput(_))
        ));
        message.message_ids.clear();
        assert!(matches!(
            deliver(&message).await,
            Err(Refusal::InvalidInput(_))
        ));
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn data_change_admits_the_actor_and_stops_at_the_depth_limit() -> anyhow::Result<()> {
        let database = database::project().await?;
        let app = event_app()?;
        let pools = admission_pool(&database, &app.project)?;
        let actor = enable_workflow(&pools, &app.project).await?;
        let mut event = serde_json::json!({
            "type":"cdc", "op":"insert", "key":{"id":7}, "new":{"id":7},
            "package_id":"shop", "entity":"orders", "table":"orders",
            "identity":{"system_id":1,"timeline":1,"commit_lsn":42,"row_ordinal":0},
            "txid":7, "commit_ts":"2026-08-15T12:00:00Z", "actor":actor, "depth":16
        });
        let mut message = change(&event)?;
        let drain = WorkloadDrain::default();
        let deliver = async |message: &wit_run::DataChange| {
            data_change(&pools, &drain, &app, "pod", message)
                .await
                .map_err(refusal)
        };
        assert!(matches!(
            deliver(&message).await,
            Err(Refusal::InvalidInput(_))
        ));
        event["depth"] = 15.into();
        event["actor"] = uuid::Uuid::new_v4().to_string().into();
        message.body = serde_json::to_vec(&event)?;
        assert!(matches!(
            deliver(&message).await,
            Err(Refusal::InvalidInput(_))
        ));
        event["actor"] = actor.to_string().into();
        // PostgreSQL jsonb cannot store a null character.
        event["new"]["text"] = "\0".into();
        message.body = serde_json::to_vec(&event)?;
        assert!(matches!(
            deliver(&message).await,
            Err(Refusal::InvalidInput(_))
        ));
        event["new"]["text"] = "valid".into();
        message.body = serde_json::to_vec(&event)?;
        let Ok(Some(run)) = deliver(&message).await else {
            anyhow::bail!("expected a leased run")
        };
        assert_eq!(run.authority.depth, 16);
        let mut observer = database::observer(&database.postgres, &database.database).await?;
        let stored: (i32, uuid::Uuid, Value) = sqlx::query_as(
            "SELECT event_depth, invoked_by_user_id, input_json FROM wamn_run.run WHERE run_id = $1")
            .bind(&run.authority.delivery).fetch_one(&mut observer).await?;
        assert_eq!(stored.0, 16);
        assert_eq!(stored.1, uuid::Uuid::from(actor));
        assert_eq!(stored.2, event);
        event["new"]["id"] = 8.into();
        message.body = serde_json::to_vec(&event)?;
        assert!(matches!(
            deliver(&message).await,
            Err(Refusal::IdempotencyConflict)
        ));
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn a_failed_data_change_logs_its_step_and_sqlstate() -> anyhow::Result<()> {
        use tracing_subscriber::layer::SubscriberExt as _;
        let (send, mut logs) = tokio::sync::mpsc::unbounded_channel();
        // Keep a second dispatcher alive, as in the handler delivery test.
        let _other = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(delivery::tests::Attempts(send)),
        );
        let database = database::project().await?;
        let app = event_app()?;
        let pools = admission_pool(&database, &app.project)?;
        let actor = enable_workflow(&pools, &app.project).await?;
        let mut admin = database.admin().await?;
        let role = WorkloadRoleFamily::Platform.acl_role();
        let grant = "SELECT, UPDATE ON catalog.workflow";
        database::execute(
            &mut admin,
            "CREATE FUNCTION wamn_run.refuse_commit() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN RAISE EXCEPTION '%', NEW.input_json USING ERRCODE = '40001'; END $$",
        )
        .await?;
        for (fail, restore, text, reason, step, sqlstate, ends) in [
            (
                format!("REVOKE {grant} FROM {role}"),
                format!("GRANT {grant} TO {role}"),
                "private label",
                "database unavailable",
                "match data-change workflow",
                "42501",
                false,
            ),
            (
                "CREATE CONSTRAINT TRIGGER refuse_commit AFTER INSERT ON wamn_run.run
                     DEFERRABLE INITIALLY DEFERRED
                     FOR EACH ROW EXECUTE FUNCTION wamn_run.refuse_commit()"
                    .into(),
                "DROP TRIGGER refuse_commit ON wamn_run.run".into(),
                "private label",
                "database unavailable",
                "commit executor transaction",
                "40001",
                false,
            ),
            // PostgreSQL jsonb cannot store a null character.
            (
                "SELECT 1".into(),
                "SELECT 1".into(),
                "private label\0",
                "invalid stored workflow contract",
                "admit and lease workflow run",
                "22P05",
                true,
            ),
        ] {
            let message = change(&serde_json::json!({
                "type":"cdc", "op":"insert", "key":{"id":7}, "new":{"id":7,"text":text},
                "package_id":"shop", "entity":"orders", "table":"orders",
                "identity":{"system_id":1,"timeline":1,"commit_lsn":42,"row_ordinal":0},
                "txid":7, "commit_ts":"2026-08-15T12:00:00Z", "actor":actor, "depth":0
            }))?;
            database::execute(&mut admin, &fail).await?;
            let drain = WorkloadDrain::default();
            let Err(failure) = data_change(&pools, &drain, &app, "pod", &message).await else {
                anyhow::bail!("{step}: the admission did not fail");
            };
            database::execute(&mut admin, &restore).await?;
            let rejection = delivery::reject(
                1,
                &failure,
                "orders",
                &message.subject,
                &message.message_ids,
            );
            let (_, attempt, _) = logs.try_recv()?;
            assert!(logs.is_empty(), "{step}: expected one log");
            assert_eq!(attempt.reason, reason, "{step}");
            assert_eq!(matches!(rejection, wit_run::Rejection::End), ends, "{step}");
            let cause = attempt.cause();
            assert_eq!(cause.get("step"), Some(&step));
            assert_eq!(cause.get("sqlstate"), Some(&sqlstate), "{step}");
            assert!(!attempt.contains("private label"), "{attempt:?}");
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn queued_admission_refuses_after_drain_starts() -> anyhow::Result<()> {
        let database = database::project().await?;
        let project = "billing".parse()?;
        let pools = admission_pool(&database, &project)?;
        let (held, _) = pools.checkout_platform(&project).await?;
        let drain = WorkloadDrain::default();
        let mut admission = std::pin::pin!(admission_write(
            &pools,
            &drain,
            &project,
            "admit schedules",
            async |_| Ok(())
        ));
        assert!(futures_util::poll!(&mut admission).is_pending());
        drain.begin_drain();
        drop(held);
        assert!(matches!(
            admission.await.unwrap_err().failure,
            AdmissionFailure::Draining
        ));
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn drain_orders_commit_admission_for_real_leases() -> anyhow::Result<()> {
        let database = database::project().await?;
        let project = "billing".parse()?;
        let pools = admission_pool(&database, &project)?;
        let mut observer = database::observer(&database.postgres, &database.database).await?;
        let principal: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM platform.\"user\" WHERE display_name = $1")
                .bind(wamn_identity_protocol::WORKFLOW_USER_NAME)
                .fetch_one(&mut observer)
                .await?;
        let run = RunAdmission {
            app: &"fixture".parse()?,
            env: &"dev".parse()?,
            workflow_id: &"scheduled".parse()?,
            workflow_version: 1,
            graph_hash: &wamn_digest::bytes_sha256(b"fixture"),
            execution_principal_id: &principal.into(),
            execution_role: "fixture",
            trigger: RunTrigger::Schedule,
            invoked_by: "schedule",
            invoked_by_user_id: None,
            idempotency_key: "scheduled-tick",
            input: &serde_json::json!({}),
            depth: None,
        };
        let drain = WorkloadDrain::default();
        let (written, mut write_finished) = tokio::sync::oneshot::channel();
        let resume = tokio::sync::Notify::new();
        let mut admission = std::pin::pin!(admission_write(
            &pools,
            &drain,
            &project,
            "admit schedules",
            async |connection| {
                let grant = PostgresRunStore::new(connection)
                    .admit_run(&run, "departing", LEASE_MS)
                    .await?;
                let RunAdmitted::Leased { run_id, .. } = grant else {
                    panic!("expected a new lease");
                };
                assert!(
                    written.send(run_id).is_ok(),
                    "observe the write before drain"
                );
                resume.notified().await;
                Ok(())
            }
        ));
        let run_id = tokio::select! {
            id = &mut write_finished => id?,
            _ = &mut admission => panic!("admission completed before drain"),
        };
        drain.begin_drain();
        resume.notify_one();
        assert!(matches!(
            admission.await.unwrap_err().failure,
            AdmissionFailure::Draining
        ));
        let persisted: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT FROM wamn_run.run WHERE run_id = $1)")
                .bind(&run_id)
                .fetch_one(&mut observer)
                .await?;
        assert!(!persisted);

        let mut admin = database.admin().await?;
        database::execute(&mut admin,
            "CREATE FUNCTION wamn_run.test_pause_commit() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN PERFORM pg_advisory_xact_lock(7421); RETURN NEW; END $$;
             CREATE CONSTRAINT TRIGGER test_pause_commit AFTER INSERT ON wamn_run.run_queue
                 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION wamn_run.test_pause_commit();
             SELECT pg_advisory_lock(7421)",
        ).await?;
        let drain = WorkloadDrain::default();
        let mut admission = std::pin::pin!(admission_write(
            &pools,
            &drain,
            &project,
            "admit schedules",
            async |connection| {
                PostgresRunStore::new(connection)
                    .admit_run(&run, "departing", LEASE_MS)
                    .await
            },
        ));
        let commit_waiting = async {
            loop {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM pg_locks
                       WHERE locktype = 'advisory' AND classid = 0 AND objid = 7421 AND NOT granted)",
                ).fetch_one(&mut observer).await?;
                if waiting {
                    return Ok::<(), sqlx::Error>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            waiting = tokio::time::timeout(std::time::Duration::from_secs(3), commit_waiting) => waiting??,
            _ = &mut admission => panic!("lease completed before drain"),
        }
        drain.begin_drain();
        let mut commits = std::pin::pin!(drain.wait_for_admitted_commits());
        assert!(futures_util::poll!(&mut commits).is_pending());
        database::execute(&mut admin, "SELECT pg_advisory_unlock(7421)").await?;
        let (grant, ()) = tokio::join!(admission, commits);
        assert!(
            matches!(grant, Ok(RunAdmitted::Leased { .. })),
            "admitted transaction commits during drain"
        );
        Ok(())
    }

    /// Each host pod runs the workflow service of every application. A schedule tick or a
    /// data change that both pods admit starts one run, and an expired lease goes to one pod.
    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn two_host_pods_admit_and_lease_each_run_once() -> anyhow::Result<()> {
        let database = database::project().await?;
        let project = "billing".parse()?;
        let pods = [
            ("pod-a", admission_pool(&database, &project)?),
            ("pod-b", admission_pool(&database, &project)?),
        ];
        let mut observer = database::observer(&database.postgres, &database.database).await?;
        let principal: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM platform.\"user\" WHERE display_name = $1")
                .bind(wamn_identity_protocol::WORKFLOW_USER_NAME)
                .fetch_one(&mut observer)
                .await?;
        let (app, env) = ("fixture".parse()?, "dev".parse()?);
        let drain = WorkloadDrain::default();
        let failed = |error: AdmissionError<'_>| anyhow::anyhow!("{error}");

        for (trigger, invoked_by, key) in [
            (RunTrigger::Schedule, "schedule", "2026-12-10T00:00:00Z"),
            (RunTrigger::DataChange, "event:source-event", "source-event"),
        ] {
            let run = RunAdmission {
                app: &app,
                env: &env,
                workflow_id: &"admitted".parse()?,
                workflow_version: 1,
                graph_hash: &wamn_digest::bytes_sha256(b"fixture"),
                execution_principal_id: &principal.into(),
                execution_role: "fixture",
                trigger,
                invoked_by,
                invoked_by_user_id: None,
                idempotency_key: key,
                input: &serde_json::json!({}),
                depth: matches!(trigger, RunTrigger::DataChange).then_some(16),
            };
            let mut admitted = Vec::new();
            for (runner, pool) in &pods {
                // The first lease expires at once, so that both pods compete for the run.
                let admission =
                    admission_write(pool, &drain, &project, "admit", async |connection| {
                        PostgresRunStore::new(connection)
                            .admit_run(&run, runner, 1)
                            .await
                    })
                    .await
                    .map_err(failed)?;
                admitted.push(admission);
            }
            let [
                RunAdmitted::Leased { run_id, generation },
                RunAdmitted::Existing { run_id: existing },
            ] = &admitted[..]
            else {
                panic!("{trigger:?}: expected one new run, got {admitted:?}");
            };
            assert_eq!(run_id, existing, "{trigger:?}");

            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let take = async |(runner, pool): &(&str, WamnPostgres)| {
                admission_write(pool, &drain, &project, "take", async |connection| {
                    PostgresRunStore::new(connection)
                        .lease_next(runner, &app, &env, LEASE_MS)
                        .await
                })
                .await
                .map_err(failed)
            };
            let (first, second) = tokio::join!(take(&pods[0]), take(&pods[1]));
            let leased: Vec<_> = [first?, second?]
                .into_iter()
                .zip(&pods)
                .filter_map(|(turn, (runner, _))| match turn {
                    LeaseTurn::Leased(LeaseResult::Ready {
                        run_id,
                        lease_generation,
                        workflow,
                        ..
                    }) => {
                        assert_eq!(
                            workflow.depth,
                            if matches!(trigger, RunTrigger::DataChange) {
                                16
                            } else {
                                0
                            }
                        );
                        Some((*runner, run_id, lease_generation))
                    }
                    _ => None,
                })
                .collect();
            let [(_, leased_run, leased_generation)] = &leased[..] else {
                panic!("{trigger:?}: expected one pod to lease the run, got {leased:?}");
            };
            assert_eq!(leased_run, run_id, "{trigger:?}");
            assert_eq!(*leased_generation, generation + 1, "{trigger:?}");

            let (runner, pool) = &pods[0];
            let renewal = admission_write(pool, &drain, &project, "renew", async |connection| {
                PostgresRunStore::new(connection)
                    .renew(run_id, runner, *generation, LEASE_MS)
                    .await
            })
            .await
            .map_err(failed)?;
            assert_eq!(renewal, LeaseRenewal::LeaseLost, "{trigger:?}");
        }
        Ok(())
    }
}
