//! [`HostRouteDelivery`] serves [`HostRouteSet::Control`] with session bearer authentication.

use std::fmt;
use std::sync::Arc;
use wamn_identity::identity::control::{control_projects_page, is_org_admin};
use wamn_routes::HostAttachment;
use wamn_routes::HostOperation;
use wamn_routes::HostRouteSet;
use wamn_routes::host_operations as routes;
use wamn_routes::host_wire::DeclaredRefusal;
use wamn_routes::host_wire::{ControlMineResult, ControlMineResultProject, Empty};

use serde_json::{Value, json};
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{Refusal, parse_route};
use wamn_identity_client::users::UserClient;

use crate::control_route::{ControlRoutes, control_page, identity_refusal, oauth_authorization};
use crate::execution::Execution;
use crate::writer::Writer;

mod landing;

#[cfg(test)]
pub(crate) mod tests;

/// The control routes of one org, through its `control` login.
pub(crate) struct HostRouteHandlers {
    /// The `control` login for reads.
    pub(crate) control: sqlx::PgPool,
    pub(crate) log_reader: Arc<crate::log_read::Reader>,
    pub(crate) log_store: Option<crate::log_read::LogStore>,
    pub(crate) retention: std::collections::BTreeMap<wamn_log_event::Severity, u32>,
    /// A second `control` login that holds one write transaction at a
    /// time, so a read never runs inside a write.
    pub(crate) writer: Writer,
    /// The identity adapter for user management.
    pub(crate) identity: UserClient,
    /// The configured identity issuer address used for project user rows.
    pub(crate) issuer: String,
    /// The `wamn_platform` login of each project environment.
    pub(crate) logins: Arc<crate::project_login::ProjectLogins>,
    pub(crate) org: wamn_registry::OrgId,
    pub(crate) registry_token_metadata: bool,
    pub(crate) kubernetes: wamn_kubernetes_client::client::KubernetesApi,
    pub(crate) worker: wamn_kubernetes::job::Worker,
    pub(crate) worker_tracing: wamn_platform_install::org::TraceSettings,
    pub(crate) connection_health: crate::connection_health::ConnectionHealth,
    pub(crate) oauth: Option<Arc<oauth_authorization::Authorization>>,
    pub(crate) control_authenticator:
        wamn_authentication::route_authentication::ControlRouteAuthenticator,
}

impl fmt::Debug for HostRouteHandlers {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Control")
            .field("org", &self.org)
            .finish_non_exhaustive()
    }
}

/// Serves the native Control route set.
pub(crate) struct HostRouteDelivery {
    handlers: HostRouteHandlers,
}

impl fmt::Debug for HostRouteDelivery {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HostRouteDelivery")
            .field("handlers", &self.handlers)
            .finish_non_exhaustive()
    }
}

impl HostRouteDelivery {
    /// Serve the native Control route set.
    pub(crate) fn new(handlers: HostRouteHandlers) -> Self {
        Self { handlers }
    }

    /// Serve an authenticated Control operation.
    async fn handle(
        &self,
        attachment: &HostAttachment,
        caller: &AuthenticatedCaller,
        payload: Value,
    ) -> Result<serde_json::Value, Refusal> {
        let principal = caller.principal_id();
        let HostRouteHandlers {
            control,
            writer,
            identity,
            issuer,
            logins,
            org,
            ..
        } = &self.handlers;
        match attachment.route.operation {
            HostOperation::AppMine => {
                parse_route(&routes::APP_MINE, &payload)?;
                let result = landing::mine(control, org, principal).await?;
                Ok(routes::APP_MINE
                    .answer(result)
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::AppDefault => {
                let choice = parse_route(&routes::APP_DEFAULT, &payload)?;
                let updated = landing::set_default(
                    writer,
                    org,
                    principal,
                    attachment.operation.as_str(),
                    choice.as_ref(),
                )
                .await?;
                if !updated {
                    return Err(Refusal::from(DeclaredRefusal::NotFound {
                        field: json!("app"),
                    }));
                }
                Ok(routes::APP_DEFAULT
                    .answer(Empty {})
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::ControlMine => {
                let mut transaction =
                    wamn_identity::identity::transaction::read_pool(control, principal)
                        .await
                        .map_err(anyhow::Error::from)?;
                let org_admin = is_org_admin(&mut transaction, principal, org)
                    .await
                    .map_err(identity_refusal)?;
                let page = control_page(&payload, attachment, principal, org)?.page;
                let projects = control_projects_page(
                    &mut transaction,
                    principal,
                    org,
                    page.after(0)
                        .map(str::parse::<wamn_registry::ProjectId>)
                        .transpose()
                        .map_err(anyhow::Error::from)?
                        .as_ref(),
                    page.read_limit(),
                )
                .await
                .map_err(identity_refusal)?;
                let (projects, next_cursor, total) =
                    page.answer(projects, |project| json!([project]));
                let mut rows = Vec::with_capacity(projects.len());
                for project in projects {
                    let project_admin = org_admin
                        || wamn_identity::identity::control::is_project_admin(
                            &mut transaction,
                            principal,
                            org,
                            &project,
                        )
                        .await
                        .map_err(identity_refusal)?;
                    rows.push(ControlMineResultProject {
                        project: project.to_string(),
                        project_admin,
                    });
                }
                let result = ControlMineResult {
                    org_admin,
                    projects: rows,
                    next_cursor,
                    total,
                };
                transaction.commit().await.map_err(anyhow::Error::from)?;
                Ok(routes::CONTROL_MINE
                    .answer(result)
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::EnvConfigure
            | HostOperation::EnvDocument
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
            | HostOperation::LogRead
            | HostOperation::ConnectionEvents
            | HostOperation::ConnectionGet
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
            | HostOperation::ProjectCreate => {
                ControlRoutes {
                    control,
                    writer,
                    identity,
                    issuer,
                    logins,
                    execution: Execution {
                        handlers: &self.handlers,
                    },
                    org,
                    connection_health: &self.handlers.connection_health,
                    oauth: self.handlers.oauth.as_deref(),
                }
                .handle(attachment, principal, payload)
                .await
            }
            HostOperation::AppUserList
            | HostOperation::AppUserLookup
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
            | HostOperation::NumberSequenceSet
            | HostOperation::PermissionMine
            | HostOperation::FileGet
            | HostOperation::FileLookup
            | HostOperation::FileDelete
            | HostOperation::FileExpose
            | HostOperation::FilePut
            | HostOperation::WorkflowAuthor
            | HostOperation::WorkflowEnable
            | HostOperation::WorkflowDisable
            | HostOperation::WorkflowList
            | HostOperation::WorkflowRun => Err(Refusal::Failed(anyhow::anyhow!(
                "the control host does not serve this operation"
            ))),
        }
    }
}

impl HostRouteDelivery {
    /// Serve a platform endpoint through native ingress.
    pub(crate) async fn http(
        &self,
        request: hyper::Request<crate::body::HttpBody>,
    ) -> hyper::Response<crate::body::HttpBody> {
        use crate::body::empty_response;

        if request.uri().path() == wamn_platform_install::provision_org::FIRST_OWNER_PATH {
            tracing::Span::current().record(
                "http.route",
                wamn_platform_install::provision_org::FIRST_OWNER_PATH,
            );
            let status = crate::first_owner::respond(&self.handlers, request).await;
            return empty_response(status);
        }
        wamn_http::native_routes::respond(
            HostRouteSet::Control,
            request,
            async |id, attachment, headers, _| {
                if let Some(path) = attachment.path() {
                    tracing::Span::current().record("http.route", path);
                }
                self.handlers
                    .control_authenticator
                    .authenticate_control(id, headers)
                    .await
                    .map(Some)
            },
            async |attachment, caller, _, payload| self.handle(attachment, &caller, payload).await,
        )
        .await
    }
}
