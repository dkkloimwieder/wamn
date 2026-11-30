//! Host-run routes (docs/architecture/execution.md#host-run-routes).
//!
//! A host route keeps the route table, credentials, CSRF treatment and
//! operation grant of any route, but the host serves it with a fixed handler
//! instead of a component. [`HostRouteDelivery`] serves the native platform
//! routes of the loaded release.

use std::fmt;
use std::sync::Arc;
use wamn_identity::identity::control::{control_projects_page, is_org_admin};
use wamn_routes::HostAttachment;
use wamn_routes::HostHandler;
use wamn_routes::HostRouteSet;
use wamn_routes::host_wire::DeclaredRefusal;
use wamn_routes::host_wire::{AppChoice, ControlMineResult, ControlMineResultProject};

use serde_json::{Value, json};
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{self, DeliveryError, DeliveryOutcome, Refusal, parse};
use wamn_identity_client::users::UserClient;

use crate::control_route::{ControlRoutes, control_page, identity_refusal, oauth_authorization};
use crate::execution::Execution;
use crate::writer::Writer;

mod landing;

#[cfg(test)]
mod tests;

/// The control routes of one org, through its `control` login.
pub(crate) struct HostRouteHandlers {
    /// The `control` login for reads.
    pub(crate) control: sqlx::PgPool,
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
    pub(crate) operation_jobs: wamn_kubernetes_client::client::KubernetesApi,
    pub(crate) worker: wamn_kubernetes::job::Worker,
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
        match attachment.route.handler {
            HostHandler::AppMine => {
                let result = landing::mine(control, org, principal).await?;
                Ok(serde_json::to_value(result).map_err(anyhow::Error::from)?)
            }
            HostHandler::AppDefault => {
                let choice: Option<AppChoice> = parse(&payload.to_string())?;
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
                Ok(json!({}))
            }
            HostHandler::ControlMine => {
                let mut transaction =
                    wamn_identity::identity::transaction::read_pool(control, principal)
                        .await
                        .map_err(anyhow::Error::from)?;
                let org_admin = is_org_admin(&mut transaction, principal, org)
                    .await
                    .map_err(identity_refusal)?;
                let page = control_page(&payload.to_string(), attachment, principal, org, None)?;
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
                Ok(serde_json::to_value(result).map_err(anyhow::Error::from)?)
            }
            _ => {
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
        }
    }
}

impl HostRouteDelivery {
    async fn deliver(
        &self,
        attachment: &HostAttachment,
        payload: Value,
        caller: AuthenticatedCaller,
    ) -> Result<DeliveryOutcome, DeliveryError> {
        let (request_id, input) = native_routes::request_element(payload, attachment)?;
        let result = self.handle(attachment, &caller, input).await;
        native_routes::delivery_outcome(attachment, request_id, result)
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
            let status = crate::first_owner::respond(&self.handlers, request).await;
            return empty_response(status);
        }
        wamn_http::native_routes::respond(
            HostRouteSet::Control,
            request,
            async |id, _, headers, _| {
                self.handlers
                    .control_authenticator
                    .authenticate_control(id, headers)
                    .await
                    .map(Some)
            },
            async |attachment, payload, caller| self.deliver(attachment, payload, caller).await,
        )
        .await
    }
}
