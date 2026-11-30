//! Application host routes served on the workload's native ingress.

use std::collections::BTreeSet;
use std::sync::Arc;
use wamn_routes::HostAttachment;
use wamn_routes::HostHandler;
use wamn_routes::HostRouteSet;

use serde_json::{Value, json};
use wamn_app::app_config::AppConfig;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{self, DeliveryError, DeliveryOutcome, Refusal};
use wamn_authentication::authorization::Authorization;
use wamn_plugin::OperationHost;
use wamn_plugin::blobstore::file_route::{FileRefusal, FileRoutes};

use super::app_route::AppRoutes;
use super::workflow::{self, Workflow};

pub(super) struct HostRouteDelivery {
    pub(super) files: FileRoutes,
    postgres: Arc<OperationHost>,
    authorization: Arc<Authorization>,
    config: Arc<AppConfig>,
    project_env_key: wamn_registry::ProjectEnvKey,
}

impl HostRouteDelivery {
    pub(super) fn new(
        files: FileRoutes,
        postgres: Arc<OperationHost>,
        authorization: Arc<Authorization>,
        config: Arc<AppConfig>,
    ) -> Self {
        let project_env_key =
            wamn_registry::project_env_key(&config.org, &config.project, &config.env);
        Self {
            files,
            postgres,
            authorization,
            config,
            project_env_key,
        }
    }

    async fn handle(
        &self,
        workflow: &Workflow,
        workload: &str,
        attachment: &HostAttachment,
        caller: AuthenticatedCaller,
        request_id: Option<&str>,
        payload: &str,
    ) -> Result<Value, Refusal<Value>> {
        match attachment.route.handler {
            HostHandler::PermissionMine => {
                let held = self
                    .authorization
                    .user_operation_permissions(
                        &self.config.project,
                        &self.project_env_key,
                        caller.principal_id(),
                    )
                    .await?;
                let enabled = workflow
                    .database
                    .executor_read(&self.config.project, async |connection| {
                        Ok(workflow::lifecycle::permissions(connection, &self.config).await?)
                    })
                    .await?;
                let permissions = if held.admin {
                    let mut served = served_references(&self.config);
                    served.extend(enabled);
                    served
                } else {
                    let mut references = held.references;
                    let enabled: BTreeSet<_> = enabled.into_iter().collect();
                    references.retain(|reference| {
                        !reference.starts_with("wamn-workflow:") || enabled.contains(reference)
                    });
                    references
                };
                Ok(json!({ "admin": held.admin, "permissions": permissions }))
            }
            HostHandler::WorkflowAuthor
            | HostHandler::WorkflowEnable
            | HostHandler::WorkflowDisable
            | HostHandler::WorkflowList
            | HostHandler::WorkflowRun => {
                workflow
                    .administer(workload, attachment, &caller, payload)
                    .await
            }
            handler if handler.is_file_json() => self
                .files
                .handle(attachment, &caller, payload)
                .await
                .map_err(|error| match error.refusal {
                    Some(refusal) => Refusal::declared(
                        refusal.code(),
                        if refusal == FileRefusal::PermissionDenied {
                            json!({ "operation": attachment.reference })
                        } else {
                            json!({ "field": error.field })
                        },
                    ),
                    None => Refusal::Failed(error.into()),
                }),
            _ => {
                AppRoutes {
                    postgres: &self.postgres,
                    pools: &workflow.database,
                    project: &self.config.project,
                    config: &self.config,
                    project_env_key: &self.project_env_key,
                }
                .handle(attachment, caller, request_id, payload)
                .await
            }
        }
    }
}

/// Public component operations and the Application host route contract.
fn served_references(config: &AppConfig) -> BTreeSet<String> {
    let registered = config
        .components
        .iter()
        .flat_map(|component| &component.operations)
        .filter(|(_, operation)| operation.public)
        .map(|(operation, _)| {
            wamn_package::sealed_operation_reference(operation.as_str()).to_owned()
        });
    let host = HostRouteSet::App
        .attachments()
        .map(|(_, attachment)| attachment.reference.clone());
    registered.chain(host).collect()
}

impl HostRouteDelivery {
    async fn deliver(
        &self,
        workflow: &Workflow,
        workload: &str,
        attachment: &HostAttachment,
        payload: Value,
        caller: AuthenticatedCaller,
    ) -> Result<DeliveryOutcome, DeliveryError> {
        let (request_id, input) = native_routes::request_element(payload, attachment)?;
        let request_id_text = request_id.as_ref().and_then(Value::as_str);
        let result = self
            .handle(
                workflow,
                workload,
                attachment,
                caller,
                request_id_text,
                &input.to_string(),
            )
            .await;
        native_routes::delivery_outcome(attachment, request_id, result)
    }
}

impl HostRouteDelivery {
    /// Serve a platform endpoint through native ingress.
    pub async fn http(
        &self,
        routing: &wamn_engine::ingress::IngressRouting,
        workflow: &Workflow,
        workload: &str,
        request: hyper::Request<wasmtime_wasi_http::WasiBody>,
    ) -> hyper::Response<wasmtime_wasi_http::WasiBody> {
        wamn_http::native_routes::respond(
            HostRouteSet::App,
            request,
            async |id, attachment, headers, bytes| {
                routing
                    .authenticate_policy(
                        &self.project_env_key,
                        id,
                        wamn_app::ingress::RoutePolicy {
                            policy: &attachment.auth_policy,
                        },
                        headers,
                        bytes,
                    )
                    .await
            },
            async |attachment, payload, caller| {
                self.deliver(workflow, workload, attachment, payload, caller)
                    .await
            },
        )
        .await
    }
}
