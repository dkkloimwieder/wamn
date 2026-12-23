//! Application host routes served on the workload's native ingress.

use std::collections::BTreeSet;
use std::sync::Arc;
use wamn_routes::HostAttachment;
use wamn_routes::HostOperation;
use wamn_routes::HostRouteSet;

use serde_json::Value;
use wamn_app::app_config::AppConfig;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{DeliveryError, Refusal, parse_route};
use wamn_authentication::authorization::Authorization;
use wamn_plugin::OperationHost;
use wamn_plugin::blobstore::file_route::{FileError, FileRefusal, FileRoutes};
use wamn_routes::host_operations as routes;
use wamn_routes::host_wire::{DeclaredRefusal, PermissionMineResult};

use super::app_route::AppRoutes;
use super::workflow::{self, Workflow};

pub(super) struct HostRouteDelivery {
    files: Arc<FileRoutes>,
    postgres: Arc<OperationHost>,
    authorization: Arc<Authorization>,
    project_env_key: wamn_registry::ProjectEnvKey,
}

fn file_refusal(attachment: &HostAttachment, error: FileError) -> Refusal {
    let refusal = match error.refusal {
        Some(FileRefusal::InvalidInput) => DeclaredRefusal::InvalidInput {
            field: error.field.into(),
            message: None,
        },
        Some(FileRefusal::PermissionDenied) => DeclaredRefusal::PermissionDenied {
            operation: attachment.reference.as_str().into(),
        },
        Some(FileRefusal::NotFound) => DeclaredRefusal::FileNotFound {
            field: error.field.into(),
        },
        Some(FileRefusal::Private) => DeclaredRefusal::FilePrivate {
            field: error.field.into(),
        },
        Some(FileRefusal::BindingRefused) => DeclaredRefusal::BindingRefused {
            field: error.field.into(),
        },
        Some(FileRefusal::Referenced) => DeclaredRefusal::FileReferenced {
            field: error.field.into(),
        },
        Some(FileRefusal::CdnHostRequired) => DeclaredRefusal::CdnHostRequired {
            field: error.field.into(),
        },
        None => return Refusal::Failed(error.into()),
    };
    refusal.into()
}

impl HostRouteDelivery {
    pub(super) fn new(
        files: Arc<FileRoutes>,
        postgres: Arc<OperationHost>,
        authorization: Arc<Authorization>,
    ) -> Self {
        let app = files.app_config();
        let project_env_key = wamn_registry::project_env_key(&app.org, &app.project, &app.env);
        Self {
            files,
            postgres,
            authorization,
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
        payload: Value,
    ) -> Result<Value, Refusal> {
        let app = self.files.app_config();
        match attachment.route.operation {
            HostOperation::PermissionMine => {
                parse_route(&routes::PERMISSION_MINE, &payload)?;
                let held = self
                    .authorization
                    .user_operation_permissions(
                        &app.project,
                        &self.project_env_key,
                        caller.principal_id(),
                    )
                    .await?;
                let enabled = workflow
                    .database
                    .executor_read(&app.project, async |connection| {
                        Ok(workflow::lifecycle::permissions(connection, app).await?)
                    })
                    .await?;
                let permissions = if held.admin {
                    let mut served = served_references(app);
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
                Ok(routes::PERMISSION_MINE
                    .answer(PermissionMineResult {
                        admin: held.admin,
                        permissions: permissions.into_iter().collect(),
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::WorkflowAuthor
            | HostOperation::WorkflowEnable
            | HostOperation::WorkflowDisable
            | HostOperation::WorkflowList
            | HostOperation::WorkflowRun => {
                workflow
                    .administer(workload, attachment, &caller, &payload)
                    .await
            }
            _ if !attachment.route.type_.is_read()
                && let Some(after_ms) = self.postgres.capture_retry_ms(&app.project) =>
            {
                Err(Refusal::Delivery(DeliveryError::Retry { after_ms }))
            }
            HostOperation::FileGet => self
                .files
                .metadata(
                    &caller,
                    attachment,
                    parse_route(&routes::FILE_GET, &payload)?,
                )
                .await
                .map_err(|error| file_refusal(attachment, error)),
            HostOperation::FileDelete => self
                .files
                .delete(
                    &caller,
                    attachment,
                    parse_route(&routes::FILE_DELETE, &payload)?,
                )
                .await
                .map_err(|error| file_refusal(attachment, error)),
            HostOperation::FileExpose => self
                .files
                .expose(
                    &caller,
                    attachment,
                    parse_route(&routes::FILE_EXPOSE, &payload)?,
                )
                .await
                .map_err(|error| file_refusal(attachment, error)),
            HostOperation::AppUserList
            | HostOperation::AppUserLookup
            | HostOperation::FileLookup
            | HostOperation::RoleList
            | HostOperation::RoleCreate
            | HostOperation::RoleDeactivate
            | HostOperation::RoleActivate
            | HostOperation::PermissionList
            | HostOperation::PermissionGrant
            | HostOperation::PermissionRevoke
            | HostOperation::UserRoleGrant
            | HostOperation::UserRoleRevoke
            | HostOperation::NumberCounterSet
            | HostOperation::NumberSequenceSet => {
                AppRoutes {
                    postgres: &self.postgres,
                    pools: &workflow.database,
                    project: &app.project,
                    config: app,
                    project_env_key: &self.project_env_key,
                }
                .handle(attachment, caller, request_id, &payload)
                .await
            }
            HostOperation::EnvConfigure
            | HostOperation::ProjectEnvDeactivate
            | HostOperation::EnvOperationStatus
            | HostOperation::ServicePrincipalCreate
            | HostOperation::ServicePrincipalDisable
            | HostOperation::PatIssue
            | HostOperation::PatList
            | HostOperation::PatRevoke
            | HostOperation::ApiServiceCreate
            | HostOperation::EdgeDeviceCreate
            | HostOperation::EdgeDeviceRevoke
            | HostOperation::ConnectionAppGrant
            | HostOperation::ConnectionAppRevoke
            | HostOperation::CaptureGapRecover
            | HostOperation::CaptureGapClose
            | HostOperation::AppStop
            | HostOperation::AppDeploy
            | HostOperation::AppRollback
            | HostOperation::SchemaDiff
            | HostOperation::SchemaApply
            | HostOperation::SchemaReset
            | HostOperation::OperationStatus
            | HostOperation::IntegrationTypeList
            | HostOperation::ExternalSystemWrite
            | HostOperation::ExternalSystemList
            | HostOperation::ExternalSystemDelete
            | HostOperation::ConnectionWrite
            | HostOperation::ConnectionAuthorize
            | HostOperation::ConnectionTest
            | HostOperation::ConnectionCopy
            | HostOperation::ConnectionSetCredential
            | HostOperation::ConnectionDeactivate
            | HostOperation::ConnectionActivate
            | HostOperation::ConnectionList
            | HostOperation::ConnectionEvents
            | HostOperation::LogRead
            | HostOperation::ConnectionGet
            | HostOperation::AppMine
            | HostOperation::AppDefault
            | HostOperation::ControlMine
            | HostOperation::UserList
            | HostOperation::UserAccess
            | HostOperation::UserCreate
            | HostOperation::UserInvite
            | HostOperation::UserActivate
            | HostOperation::UserDeactivate
            | HostOperation::ProjectList
            | HostOperation::OrgAdminGrant
            | HostOperation::OrgAdminRevoke
            | HostOperation::EnvList
            | HostOperation::EnvDocument
            | HostOperation::EnvStatus
            | HostOperation::MemberList
            | HostOperation::MemberGrant
            | HostOperation::MemberRevoke
            | HostOperation::ProjectAdminGrant
            | HostOperation::ProjectAdminRevoke
            | HostOperation::EnvActivate
            | HostOperation::EnvDeactivate
            | HostOperation::ProjectActivate
            | HostOperation::ProjectDeactivate
            | HostOperation::ProjectCreate
            | HostOperation::FilePut => Err(Refusal::Failed(anyhow::anyhow!(
                "the application host does not serve this operation here"
            ))),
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
    /// Serve a platform endpoint through native ingress.
    pub async fn http(
        &self,
        routing: &wamn_engine::ingress::IngressRouting,
        workflow: &Workflow,
        workload: &str,
        request: hyper::Request<wasmtime_wasi_http::WasiBody>,
    ) -> hyper::Response<wasmtime_wasi_http::WasiBody> {
        let project = &self.files.app_config().project;
        let request = match self
            .files
            .http(routing, request, || self.postgres.capture_retry_ms(project))
            .await
        {
            std::ops::ControlFlow::Break(response) => return response,
            std::ops::ControlFlow::Continue(request) => request,
        };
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
            async |attachment, caller, request_id, payload| {
                // Only authorized platform routes pay for the larger dispatch future.
                Box::pin(self.handle(workflow, workload, attachment, caller, request_id, payload))
                    .await
            },
        )
        .await
    }
}
