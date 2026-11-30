//! Author and change the enabled workflow under the project lifecycle lock.

use anyhow::Context as _;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use wamn_app::app_config::{AppConfig, check_authored_workflow};
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::DeliveryError;
use wamn_identity_protocol::PrincipalId;
use wamn_package::canonical_name::CanonicalName;
use wamn_plugin::operation_sql::{administration_transaction, begin_administration};
use wamn_plugin::workflow::{self, WorkflowTrigger};
use wamn_postgres::{WamnPostgres, advisory_lock};
use wamn_routes::HostAttachment;
use wamn_routes::HostOperation;
use wamn_routes::host_operations as routes;
use wamn_routes::host_wire::{
    WorkflowAuthorRequest, WorkflowAuthorResult, WorkflowDisableRequest, WorkflowRunResult,
};
use wamn_workflow_graph::{GraphTrigger, WorkflowGraph};

use super::{
    RunNow, Workflow, Workload,
    broker::{Broker, Consumer},
};
use wamn_app::native_routes::{Refusal, parse_route};

impl Workflow {
    pub(in crate::host) async fn administer(
        &self,
        workload: &str,
        attachment: &HostAttachment,
        caller: &AuthenticatedCaller,
        payload: &Value,
    ) -> Result<Value, Refusal<Value>> {
        let state = self
            .workload(workload)
            .map_err(|error| entry_refusal(&error))?;
        let app = &state.app;
        if attachment.route.operation == HostOperation::WorkflowRun {
            let run = parse_route(&routes::WORKFLOW_RUN, payload)?;
            let id = self
                .run_now(RunNow {
                    workload,
                    workflow_id: run.workflow_id.as_str(),
                    caller,
                    run_as: run.run_as,
                    input: &run.input_json,
                    idempotency_key: run.idempotency_key.as_str(),
                })
                .await
                .map_err(|error| entry_refusal(&error))?
                .ok_or_else(|| {
                    Refusal::declared("workflow_not_enabled", json!({"field": "workflow_id"}))
                })?;
            return Ok(routes::WORKFLOW_RUN
                .answer(WorkflowRunResult { run_id: id })
                .map_err(anyhow::Error::from)?);
        }
        let handler = attachment.route.operation;
        let operation = CanonicalName::from(attachment.operation.clone());
        if matches!(
            handler,
            HostOperation::WorkflowEnable | HostOperation::WorkflowDisable
        ) {
            let route = if handler == HostOperation::WorkflowEnable {
                &routes::WORKFLOW_ENABLE
            } else {
                &routes::WORKFLOW_DISABLE
            };
            let version = parse_route(route, payload)?;
            let broker = Arc::clone(&self.broker);
            let pools = Arc::clone(&self.database);
            let principal = *caller.principal_id();
            // Finish the database and broker change even if the HTTP caller leaves.
            return tokio::spawn(async move {
                change(
                    pools.as_ref(),
                    &broker,
                    &state,
                    &principal,
                    &operation,
                    handler,
                    version,
                )
                .await
            })
            .await
            .context("finish workflow lifecycle operation")?;
        }
        administration_transaction(
            self.database.as_ref(),
            &app.project,
            caller.principal_id(),
            &operation,
            async |connection| {
                let response = match handler {
                    HostOperation::WorkflowList => {
                        parse_route(&routes::WORKFLOW_LIST, payload)?;
                        let result = workflow::list(connection, app)
                            .await
                            .map_err(anyhow::Error::from)?;
                        routes::WORKFLOW_LIST.answer(WorkflowAuthorResult { result })
                    }
                    HostOperation::WorkflowAuthor => {
                        require_lock(
                            workflow::try_author_lock(connection, app)
                                .await
                                .map_err(anyhow::Error::from)?,
                        )?;
                        let request = parse_route(&routes::WORKFLOW_AUTHOR, payload)?;
                        let result = author(connection, app, caller, request).await?;
                        routes::WORKFLOW_AUTHOR.answer(WorkflowAuthorResult { result })
                    }
                    _ => return Err(Refusal::Delivery(DeliveryError::SourceNotFound)),
                };
                Ok(response.map_err(anyhow::Error::from)?)
            },
        )
        .await?
    }
}

fn require_lock(held: bool) -> Result<(), Refusal<Value>> {
    if held {
        Ok(())
    } else {
        Err(Refusal::declared("apply_in_progress", json!({})))
    }
}

enum ConsumerChange {
    Keep,
    DeleteAfterCommit(Consumer),
    DeleteOnRollback(Consumer),
}

async fn change(
    pools: &WamnPostgres,
    broker: &Broker,
    workload: &Workload,
    principal: &PrincipalId,
    operation: &CanonicalName,
    handler: HostOperation,
    version: WorkflowDisableRequest,
) -> Result<Value, Refusal<Value>> {
    let app = &workload.app;
    let mut session = begin_administration(pools, &app.project, principal, operation).await?;
    let connection = session.connection();
    // Keep the same key through commit and broker settlement so another host
    // cannot enable a replacement while this host deletes its predecessor.
    let outcome = async {
        require_lock(
            advisory_lock::try_env_lock(connection, &app.org, &app.env)
                .await
                .map_err(anyhow::Error::from)?,
        )?;
        match handler {
            HostOperation::WorkflowEnable => enable(connection, broker, workload, &version).await,
            HostOperation::WorkflowDisable => disable(connection, broker, workload, &version).await,
            _ => Err(Refusal::Delivery(DeliveryError::SourceNotFound)),
        }
    }
    .await;
    let ended = if outcome.is_ok() {
        workflow::commit_change(connection).await
    } else {
        workflow::rollback_change(connection).await
    };
    let cleanup = match (&outcome, ended.is_ok()) {
        (Ok(ConsumerChange::DeleteAfterCommit(consumer)), true)
        | (Ok(ConsumerChange::DeleteOnRollback(consumer)), false) => consumer.delete().await,
        _ => Ok(()),
    };
    if let Err(error) = ended {
        if let Err(cleanup) = cleanup {
            tracing::warn!(error = %cleanup, workflow_id = %version.workflow_id, "compensate workflow consumer creation");
        }
        return Err(Refusal::Failed(
            anyhow::Error::from(error).context("end the workflow lifecycle transaction"),
        ));
    }
    advisory_lock::unlock_all_advisory_locks(connection)
        .await
        .map_err(anyhow::Error::from)?;
    session.repool();
    cleanup?;
    outcome?;
    let result = WorkflowAuthorResult {
        result: version_result(version),
    };
    let response = match handler {
        HostOperation::WorkflowEnable => routes::WORKFLOW_ENABLE.answer(result),
        HostOperation::WorkflowDisable => routes::WORKFLOW_DISABLE.answer(result),
        _ => return Err(Refusal::Delivery(DeliveryError::SourceNotFound)),
    };
    Ok(response.map_err(anyhow::Error::from)?)
}

async fn author(
    connection: &mut PgConnection,
    app: &AppConfig,
    caller: &AuthenticatedCaller,
    request: WorkflowAuthorRequest,
) -> Result<Value, Refusal<Value>> {
    let graph = WorkflowGraph::parse(&request.graph).map_err(invalid_graph)?;
    let version = i32::try_from(graph.version).map_err(invalid_graph)?;
    let role = request.execution_role.as_deref();
    let checked = check_authored_workflow(app, &graph, role).map_err(invalid_graph)?;
    if let GraphTrigger::Request { path } = checked.entry {
        check_path(connection, app, &graph.graph_id, path).await?;
    }
    let Some(hash) = workflow::insert_version(
        connection,
        app,
        &graph,
        version,
        checked.entry,
        role,
        caller.principal_id(),
    )
    .await
    .map_err(anyhow::Error::from)?
    else {
        return Err(Refusal::declared("workflow_version_exists", json!({})));
    };
    Ok(json!({"workflow_id": graph.graph_id, "version": version, "graph_hash": hash}))
}

async fn check_path(
    connection: &mut PgConnection,
    app: &AppConfig,
    id: &CanonicalName,
    path: &str,
) -> Result<(), Refusal<Value>> {
    if workflow::path_taken(connection, app, id, path)
        .await
        .map_err(anyhow::Error::from)?
    {
        Err(Refusal::declared(
            "workflow_path_taken",
            json!({"path": path}),
        ))
    } else {
        Ok(())
    }
}

async fn enable(
    connection: &mut PgConnection,
    broker: &Broker,
    workload: &Workload,
    version: &WorkflowDisableRequest,
) -> Result<ConsumerChange, Refusal<Value>> {
    let app = &workload.app;
    let row = workflow::load_version(connection, app, &version.workflow_id, version.version)
        .await
        .map_err(anyhow::Error::from)?
        .ok_or_else(unknown_version)?;
    let value = row.graph().map_err(anyhow::Error::from)?;
    let graph = WorkflowGraph::parse(&value).map_err(invalid_graph)?;
    let hash = row.hash().map_err(anyhow::Error::from)?;
    if graph.graph_hash() != hash {
        return Err(invalid_graph("workflow graph hash does not match"));
    }
    let role = row.role().map_err(anyhow::Error::from)?;
    let checked = check_authored_workflow(app, &graph, role).map_err(invalid_graph)?;
    if let GraphTrigger::Request { path } = checked.entry {
        check_path(connection, app, &version.workflow_id, path).await?;
    }
    if row.enabled().map_err(anyhow::Error::from)? {
        if !matches!(checked.entry, GraphTrigger::DataChange { .. }) {
            // A retry of a trigger change must finish any post-commit deletion.
            if workflow::previously_had_consumer(connection, app, &version.workflow_id)
                .await
                .map_err(anyhow::Error::from)?
            {
                return Ok(ConsumerChange::DeleteAfterCommit(
                    broker.consumer(workload, &version.workflow_id).await?,
                ));
            }
        }
        return Ok(ConsumerChange::Keep);
    }
    let data_change = if let GraphTrigger::DataChange { entity, ops, .. } = checked.entry {
        let consumer = broker.consumer(workload, &version.workflow_id).await?;
        let start = consumer
            .last_sequence()
            .await?
            .checked_add(1)
            .context("workflow source stream sequence overflow")?;
        Some((consumer, start, entity, ops))
    } else {
        None
    };
    let previous_trigger =
        workflow::enable_version(connection, app, &version.workflow_id, version.version)
            .await
            .map_err(anyhow::Error::from)?;
    let had_data_change = previous_trigger == Some(WorkflowTrigger::DataChange);
    if let Some((consumer, start, entity, ops)) = data_change {
        let already_owned = had_data_change && consumer.exists().await?;
        let filters = ops
            .iter()
            .map(|op| {
                wamn_registry::name::event_subject(
                    &app.org,
                    &app.project,
                    &app.env,
                    &format!("{entity}.{}", op.as_str()),
                )
            })
            .collect();
        consumer.create(filters, start).await?;
        // A rollback keeps another version's existing consumer.
        return Ok(if already_owned {
            ConsumerChange::Keep
        } else {
            ConsumerChange::DeleteOnRollback(consumer)
        });
    }
    if had_data_change {
        let consumer = broker.consumer(workload, &version.workflow_id).await?;
        return Ok(ConsumerChange::DeleteAfterCommit(consumer));
    }
    Ok(ConsumerChange::Keep)
}

async fn disable(
    connection: &mut PgConnection,
    broker: &Broker,
    workload: &Workload,
    version: &WorkflowDisableRequest,
) -> Result<ConsumerChange, Refusal<Value>> {
    let app = &workload.app;
    let trigger = workflow::disable_version(connection, app, &version.workflow_id, version.version)
        .await
        .map_err(anyhow::Error::from)?
        .ok_or_else(unknown_version)?;
    if trigger != WorkflowTrigger::DataChange {
        return Ok(ConsumerChange::Keep);
    }
    if workflow::has_enabled_data_change(connection, app, &version.workflow_id)
        .await
        .map_err(anyhow::Error::from)?
    {
        return Ok(ConsumerChange::Keep);
    }
    Ok(ConsumerChange::DeleteAfterCommit(
        broker.consumer(workload, &version.workflow_id).await?,
    ))
}

fn version_result(version: WorkflowDisableRequest) -> Value {
    json!({"workflow_id": String::from(version.workflow_id), "version": version.version})
}

fn invalid_graph(error: impl std::fmt::Display) -> Refusal<Value> {
    Refusal::declared(
        "invalid_input",
        json!({"field": "graph", "message": error.to_string()}),
    )
}

fn unknown_version() -> Refusal<Value> {
    Refusal::declared("workflow_version_not_found", json!({}))
}

fn entry_refusal(error: &super::Refusal) -> Refusal<Value> {
    use super::Refusal as Entry;
    let (code, field) = match error {
        Entry::InvalidInput(_) => ("invalid_input", "run_as"),
        Entry::ActiveRoleRequired => ("active_role_required", "run_as"),
        Entry::IdempotencyConflict => ("idempotency_conflict", "idempotency_key"),
        _ => return Refusal::Delivery(DeliveryError::ExecutionFailed),
    };
    Refusal::declared(code, json!({"field": field}))
}

/// Return the grant references of the enabled Request workflows of this application.
pub(in crate::host) async fn permissions(
    connection: &mut PgConnection,
    app: &AppConfig,
) -> Result<Vec<String>, sqlx::Error> {
    let ids = workflow::request_workflow_ids(connection, app).await?;
    Ok(ids
        .iter()
        .map(|id| wamn_routes::workflow_permission(&app.app, id))
        .collect())
}
