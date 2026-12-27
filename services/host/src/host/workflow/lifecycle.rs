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
use wamn_plugin::operation_sql::{
    administration_transaction, prepare_administration, run_administration_transaction,
};
use wamn_plugin::run_store::PostgresRunStore;
use wamn_plugin::workflow::{self, WorkflowTrigger};
use wamn_postgres::{BoundIdentity, WamnPostgres, advisory_lock};
use wamn_routes::HostAttachment;
use wamn_routes::HostOperation;
use wamn_routes::host_operations as routes;
use wamn_routes::host_wire::{
    DeclaredRefusal, WorkflowAuthorRequest, WorkflowAuthorResult, WorkflowDisableRequest,
    WorkflowRunResult,
};
use wamn_workflow_graph::{GraphTrigger, WorkflowGraph};

use super::{RunNow, Workflow, Workload, broker::Broker};
use wamn_app::native_routes::{Refusal, parse_route};

impl Workflow {
    pub(in crate::host) async fn administer(
        &self,
        workload: &str,
        attachment: &HostAttachment,
        caller: &AuthenticatedCaller,
        payload: &Value,
    ) -> Result<Value, Refusal> {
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
                .ok_or_else(|| DeclaredRefusal::WorkflowNotEnabled {
                    field: "workflow_id".into(),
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

fn require_lock(held: bool) -> Result<(), Refusal> {
    if held {
        Ok(())
    } else {
        Err(DeclaredRefusal::ApplyInProgress {}.into())
    }
}

async fn change(
    pools: &WamnPostgres,
    broker: &Broker,
    workload: &Workload,
    principal: &PrincipalId,
    operation: &CanonicalName,
    handler: HostOperation,
    version: WorkflowDisableRequest,
) -> Result<Value, Refusal> {
    let app = &workload.app;
    let (mut session, identity) =
        prepare_administration(pools, &app.project, principal, operation).await?;
    let connection = session.connection();
    // Keep the session lock across database and broker changes to exclude a concurrent enable.
    let locked = advisory_lock::try_env_lock(connection, &app.org, &app.env)
        .await
        .map_err(anyhow::Error::from)?;
    if let Err(refusal) = require_lock(locked) {
        session.repool();
        return Err(refusal);
    }
    let outcome = match handler {
        HostOperation::WorkflowEnable => {
            enable(connection, &identity, broker, workload, &version).await?
        }
        HostOperation::WorkflowDisable => {
            disable(connection, &identity, broker, workload, &version).await?
        }
        _ => Err(Refusal::Delivery(DeliveryError::SourceNotFound)),
    };
    advisory_lock::unlock_all_advisory_locks(connection)
        .await
        .map_err(anyhow::Error::from)?;
    session.repool();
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
) -> Result<Value, Refusal> {
    let graph = WorkflowGraph::parse(&request.graph).map_err(invalid_graph)?;
    let version = i32::try_from(graph.version).map_err(invalid_graph)?;
    let role = request.execution_role.as_deref();
    let checked = check_authored_workflow(app, &graph, role).map_err(invalid_graph)?;
    require_published_source(connection, app, checked.entry).await?;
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
        return Err(DeclaredRefusal::WorkflowVersionExists {}.into());
    };
    Ok(json!({"workflow_id": graph.graph_id, "version": version, "graph_hash": hash}))
}

async fn check_path(
    connection: &mut PgConnection,
    app: &AppConfig,
    id: &CanonicalName,
    path: &str,
) -> Result<(), Refusal> {
    if workflow::path_taken(connection, app, id, path)
        .await
        .map_err(anyhow::Error::from)?
    {
        Err(DeclaredRefusal::WorkflowPathTaken { path: path.into() }.into())
    } else {
        Ok(())
    }
}

async fn require_published_source(
    connection: &mut PgConnection,
    app: &AppConfig,
    trigger: &GraphTrigger,
) -> Result<(), Refusal> {
    if let GraphTrigger::DataChange {
        package, entity, ..
    } = trigger
        && !PostgresRunStore::new(connection)
            .source_published(app, package, entity)
            .await
            .map_err(anyhow::Error::from)?
    {
        return Err(invalid_graph(format!(
            "data-change source {package}/{entity} is missing from the capture publication"
        )));
    }
    Ok(())
}

enum EnableChange {
    Keep,
    DeleteConsumer,
    Enable(Option<ConsumerChange>),
}

enum ConsumerChange {
    Create {
        filters: Vec<String>,
        already_enabled: bool,
    },
    Delete,
}

async fn enable(
    connection: &mut PgConnection,
    identity: &BoundIdentity,
    broker: &Broker,
    workload: &Workload,
    version: &WorkflowDisableRequest,
) -> anyhow::Result<Result<(), Refusal>> {
    let app = &workload.app;
    let change = match run_administration_transaction(connection, identity, async |connection| {
        prepare_enable(connection, app, version).await
    })
    .await?
    {
        Ok(EnableChange::Keep) => return Ok(Ok(())),
        Ok(EnableChange::DeleteConsumer) => {
            return Ok(delete_consumer(broker, workload, &version.workflow_id).await);
        }
        Ok(EnableChange::Enable(change)) => change,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let remove = matches!(change, Some(ConsumerChange::Delete));
    let create = if let Some(ConsumerChange::Create {
        filters,
        already_enabled,
    }) = change
    {
        let prepared = async {
            let consumer = broker.consumer(workload, &version.workflow_id).await?;
            if consumer.exists().await? {
                if already_enabled {
                    return Ok(None);
                }
                consumer.delete().await?;
            }
            Ok::<_, anyhow::Error>(Some(consumer))
        }
        .await;
        match prepared {
            Ok(Some(consumer)) => Some((consumer, filters, already_enabled)),
            Ok(None) => return Ok(Ok(())),
            Err(error) => return Ok(Err(error.into())),
        }
    } else {
        None
    };
    let outcome = commit_enable(connection, identity, app, version, create).await?;
    if remove && outcome.is_ok() {
        return Ok(delete_consumer(broker, workload, &version.workflow_id).await);
    }
    Ok(outcome)
}

pub(super) async fn commit_enable(
    connection: &mut PgConnection,
    identity: &BoundIdentity,
    app: &AppConfig,
    version: &WorkflowDisableRequest,
    create: Option<(super::broker::Consumer, Vec<String>, bool)>,
) -> anyhow::Result<Result<(), Refusal>> {
    let cleanup_context =
        |cleanup: anyhow::Error| format!("remove consumer after failed enable: {cleanup:#}");
    let created = if let Some((consumer, filters, already_enabled)) = create {
        if let Err(error) = consumer.create(filters).await {
            // The server may have created the consumer before its reply was lost.
            if !already_enabled && let Err(cleanup) = consumer.delete().await {
                return Ok(Err(error.context(cleanup_context(cleanup)).into()));
            }
            return Ok(Err(error.into()));
        }
        Some(consumer)
    } else {
        None
    };
    let result = run_administration_transaction(connection, identity, async |connection| {
        workflow::enable_version(connection, app, &version.workflow_id, version.version).await
    })
    .await;
    let error = match result {
        Ok(Ok(())) => return Ok(Ok(())),
        Ok(Err(error)) => anyhow::Error::from(error),
        Err(error) => {
            // An uncertain commit or failed read leaves the consumer for the next enable to reuse or remove.
            if let Some(consumer) = created {
                let enabled =
                    run_administration_transaction(connection, identity, async |connection| {
                        workflow::load_version(
                            connection,
                            app,
                            &version.workflow_id,
                            version.version,
                        )
                        .await?
                        .map(|row| row.enabled())
                        .transpose()
                    })
                    .await;
                if matches!(enabled, Ok(Ok(None | Some(false))))
                    && let Err(cleanup) = consumer.delete().await
                {
                    return Err(error.context(cleanup_context(cleanup)));
                }
            }
            return Err(error);
        }
    };
    if let Some(consumer) = created
        && let Err(cleanup) = consumer.delete().await
    {
        let error = error.context(cleanup_context(cleanup));
        return Ok(Err(error.into()));
    }
    Ok(Err(error.into()))
}

async fn prepare_enable(
    connection: &mut PgConnection,
    app: &AppConfig,
    version: &WorkflowDisableRequest,
) -> Result<EnableChange, Refusal> {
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
    require_published_source(connection, app, checked.entry).await?;
    if let GraphTrigger::Request { path } = checked.entry {
        check_path(connection, app, &version.workflow_id, path).await?;
    }
    let enabled = row.enabled().map_err(anyhow::Error::from)?;
    if let GraphTrigger::DataChange {
        package,
        entity,
        ops,
    } = checked.entry
    {
        if workflow::has_other_enabled_data_change(
            connection,
            app,
            &version.workflow_id,
            version.version,
        )
        .await
        .map_err(anyhow::Error::from)?
        {
            return Err(invalid_graph(
                "disable the current Data change version first",
            ));
        }
        let filters = ops
            .iter()
            .map(|op| {
                wamn_event::subject(
                    &app.org,
                    &app.project,
                    &app.env,
                    package,
                    entity.as_str(),
                    *op,
                )
            })
            .collect();
        return Ok(EnableChange::Enable(Some(ConsumerChange::Create {
            filters,
            already_enabled: enabled,
        })));
    }
    if enabled {
        // Finish any pending consumer deletion on retry.
        let remove = workflow::previously_had_consumer(connection, app, &version.workflow_id)
            .await
            .map_err(anyhow::Error::from)?;
        return Ok(if remove {
            EnableChange::DeleteConsumer
        } else {
            EnableChange::Keep
        });
    }
    let remove = workflow::has_other_enabled_data_change(
        connection,
        app,
        &version.workflow_id,
        version.version,
    )
    .await
    .map_err(anyhow::Error::from)?;
    Ok(EnableChange::Enable(
        remove.then_some(ConsumerChange::Delete),
    ))
}

async fn disable(
    connection: &mut PgConnection,
    identity: &BoundIdentity,
    broker: &Broker,
    workload: &Workload,
    version: &WorkflowDisableRequest,
) -> anyhow::Result<Result<(), Refusal>> {
    let app = &workload.app;
    let remove = match run_administration_transaction(connection, identity, async |connection| {
        let trigger =
            workflow::version_trigger(connection, app, &version.workflow_id, version.version)
                .await
                .map_err(anyhow::Error::from)?
                .ok_or_else(unknown_version)?;
        let remove = trigger == WorkflowTrigger::DataChange
            && !workflow::has_other_enabled_data_change(
                connection,
                app,
                &version.workflow_id,
                version.version,
            )
            .await
            .map_err(anyhow::Error::from)?;
        Ok(remove)
    })
    .await?
    {
        Ok(remove) => remove,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let consumer = if remove {
        match broker.consumer(workload, &version.workflow_id).await {
            Ok(consumer) => Some(consumer),
            Err(error) => return Ok(Err(error.into())),
        }
    } else {
        None
    };
    if let Err(error) = run_administration_transaction(connection, identity, async |connection| {
        workflow::disable_version(connection, app, &version.workflow_id, version.version).await
    })
    .await?
    {
        return Ok(Err(anyhow::Error::from(error).into()));
    }
    if let Some(consumer) = consumer {
        return Ok(consumer.delete().await.map_err(Refusal::from));
    }
    Ok(Ok(()))
}

async fn delete_consumer(
    broker: &Broker,
    workload: &Workload,
    workflow_id: &CanonicalName,
) -> Result<(), Refusal> {
    broker
        .consumer(workload, workflow_id)
        .await?
        .delete()
        .await?;
    Ok(())
}

fn version_result(version: WorkflowDisableRequest) -> Value {
    json!({"workflow_id": String::from(version.workflow_id), "version": version.version})
}

fn invalid_graph(error: impl std::fmt::Display) -> Refusal {
    DeclaredRefusal::InvalidInput {
        field: "graph".into(),
        message: Some(error.to_string()),
    }
    .into()
}

fn unknown_version() -> Refusal {
    DeclaredRefusal::WorkflowVersionNotFound {}.into()
}

fn entry_refusal(error: &super::Refusal) -> Refusal {
    use super::Refusal as Entry;
    let refusal = match error {
        Entry::InvalidInput(_) => DeclaredRefusal::InvalidInput {
            field: "run_as".into(),
            message: None,
        },
        Entry::ActiveRoleRequired => DeclaredRefusal::ActiveRoleRequired {
            field: "run_as".into(),
        },
        Entry::IdempotencyConflict => DeclaredRefusal::IdempotencyConflict {
            field: "idempotency_key".into(),
        },
        _ => return Refusal::Delivery(DeliveryError::ExecutionFailed),
    };
    refusal.into()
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
