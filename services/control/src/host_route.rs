//! Host-run routes (docs/architecture/execution.md#host-run-routes).
//!
//! A host route keeps the route table, credentials, CSRF treatment and
//! operation grant of any route, but the host serves it with a fixed handler
//! instead of a component. [`HostRouteDelivery`] serves the native platform
//! routes of the loaded release.

use std::fmt;
use std::sync::Arc;
use wamn_identity::identity::control::{control_projects_page, is_org_admin};
use wamn_routes::HOST_ROUTE_BODY_LIMIT;
use wamn_routes::HostAttachment;
use wamn_routes::HostHandler;
use wamn_routes::HostRouteSet;
use wamn_routes::host_wire::DeclaredRefusal;
use wamn_routes::host_wire::{AppChoice, ControlMineResult, ControlMineResultProject};

use serde_json::{Value, json};
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{DeliveryError, DeliveryOutcome, resolve_authorized_host_route};
use wamn_identity_client::users::UserClient;
use wamn_package::canonical_name::CanonicalName;

use crate::control_route::{ControlRoutes, Refusal, control_page, oauth_authorization, parse};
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
                    wamn_identity::identity::transaction::read_pool(control, principal).await?;
                let org_admin = is_org_admin(&mut transaction, principal, org).await?;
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
                .await?;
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
                        .await?;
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
                transaction.commit().await?;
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

/// The one request element of a host route request: its request id and its input. A
/// read carries its input as the request element, and a write carries a request id and
/// its input under `value`, as every generated route takes them. Any other
/// payload is `None`.
fn request_element(payload: Value, attachment: &HostAttachment) -> Option<(Option<String>, Value)> {
    let Value::Array(request_elements) = payload else {
        return None;
    };
    let [Value::Object(mut request_element)] = <[Value; 1]>::try_from(request_elements).ok()?
    else {
        return None;
    };
    if attachment.route.type_.is_read() {
        return Some((None, Value::Object(request_element)));
    }
    let Some(Value::String(request_id)) = request_element.remove("request_id") else {
        return None;
    };
    let value = request_element
        .remove("value")
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    let valid_value = value.is_object()
        || (attachment.route.handler == HostHandler::AppDefault && value.is_null());
    (request_element.is_empty() && !request_id.is_empty() && valid_value)
        .then_some((Some(request_id), value))
}

impl HostRouteDelivery {
    pub(crate) async fn deliver(
        &self,
        id: &CanonicalName,
        payload: Value,
        caller: Option<AuthenticatedCaller>,
    ) -> Result<DeliveryOutcome, DeliveryError> {
        let attachment = resolve_authorized_host_route(HostRouteSet::Control, id, caller.as_ref())
            .ok_or(DeliveryError::SourceNotFound)??;
        let caller = caller.expect("a resolved host route has its caller");
        let Some((request_id, input)) = request_element(payload, attachment) else {
            return Err(DeliveryError::InvalidPayload);
        };
        // The answer is the one outcome of the one request element, as a generated
        // route answers. A read carries no request id and echoes none.
        let outcome = |member: &str, value: Value| {
            let mut request_element = serde_json::Map::new();
            if let Some(request_id) = &request_id {
                request_element.insert("request_id".to_owned(), json!(request_id));
            }
            request_element.insert(member.to_owned(), value);
            Ok(Value::Array(vec![Value::Object(request_element)]).to_string())
        };
        match self.handle(attachment, &caller, input).await {
            Ok(result) => outcome("value", result),
            Err(Refusal::Declared(error)) => outcome(
                "error",
                serde_json::to_value(error).map_err(|_| DeliveryError::ExecutionFailed)?,
            ),
            Err(Refusal::Delivery(error)) => Err(error),
            Err(Refusal::Failed(error)) => {
                tracing::warn!(
                    error = %error,
                    reference = attachment.reference,
                    "host route failed"
                );
                Err(DeliveryError::ExecutionFailed)
            }
        }
    }
}

impl HostRouteDelivery {
    /// Serve a platform endpoint through native ingress.
    pub(crate) async fn http(
        &self,
        request: hyper::Request<crate::body::HttpBody>,
    ) -> hyper::Response<crate::body::HttpBody> {
        use crate::body::{ReadError, empty_response, json_response, read_limited};

        if request.uri().path() == wamn_platform_install::provision_org::FIRST_OWNER_PATH {
            let status = crate::first_owner::respond(&self.handlers, request).await;
            return empty_response(status);
        }
        let Some((id, attachment)) = HostRouteSet::Control.attachments().find(|(_, attachment)| {
            attachment.definition["route"]["path"].as_str() == Some(request.uri().path())
        }) else {
            return json_response(404, &json!({"error":{"code":"route-not-found"}}));
        };
        if attachment.definition["route"]["method"].as_str() != Some(request.method().as_str()) {
            return json_response(405, &json!({"error":{"code":"method-not-allowed"}}));
        }
        let headers = request
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                value.to_str().ok().map(|value| wamn_app::ingress::Header {
                    name: name.to_string(),
                    value: value.to_owned(),
                })
            })
            .collect::<Vec<_>>();
        let query = request.uri().query().unwrap_or_default().to_owned();
        let read = attachment.route.type_.is_read();
        let bytes = match read_limited(request.into_body(), HOST_ROUTE_BODY_LIMIT as u64).await {
            Ok(bytes) => bytes,
            Err(ReadError::Invalid(_error)) => {
                return json_response(400, &json!({"error":{"code":"invalid-body"}}));
            }
            Err(ReadError::TooLarge) => {
                return json_response(413, &json!({"error":{"code":"body-too-large"}}));
            }
        };
        let caller = match self
            .handlers
            .control_authenticator
            .authenticate_control(id, &headers)
            .await
        {
            Ok(caller) => Some(caller),
            Err(error) => {
                return json_response(error.status, &json!({"error":{"code":error.code}}));
            }
        };
        let payload = if read {
            let parsed = wamn_routes::read_query::decode_read_query(&query);
            match parsed {
                Ok(input) => json!([input]),
                Err(_) => return json_response(400, &json!({"error":{"code":"invalid-query"}})),
            }
        } else {
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(input) => input,
                Err(_) => return json_response(400, &json!({"error":{"code":"malformed-json"}})),
            }
        };
        match self.deliver(id, payload, caller).await {
            Ok(body) => match serde_json::from_str(&body) {
                Ok(body) => json_response(200, &body),
                Err(_) => json_response(503, &json!({"error":{"code":"execution-failed"}})),
            },
            Err(DeliveryError::PermissionDenied(denial)) => json_response(
                403,
                &json!({"error":{"code":"permission-denied", "operation": denial.operation}}),
            ),
            _ => json_response(503, &json!({"error":{"code":"execution-failed"}})),
        }
    }
}
