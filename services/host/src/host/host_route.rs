//! Application host routes served on the workload's native ingress.

use std::collections::BTreeSet;
use std::sync::Arc;
use wamn_routes::HOST_ROUTE_BODY_LIMIT;
use wamn_routes::HostAttachment;
use wamn_routes::HostHandler;
use wamn_routes::HostRouteSet;

use serde_json::{Value, json};
use wamn_app::app_config::AppConfig;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{DeliveryError, DeliveryOutcome, resolve_authorized_host_route};
use wamn_authentication::authorization::Authorization;
use wamn_plugin::OperationHost;
use wamn_plugin::blobstore::file_route::{FileRefusal, FileRoutes};

use super::app_route::AppRoutes;
use super::route_refusal::Refusal;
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
    ) -> Result<Value, Refusal> {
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
            handler if is_file_json_route(handler) => self
                .files
                .handle(attachment, &caller, payload)
                .await
                .map_err(|error| match error.refusal {
                    Some(refusal) => Refusal::Declared {
                        code: refusal.code(),
                        detail: if refusal == FileRefusal::PermissionDenied {
                            json!({ "operation": attachment.reference })
                        } else {
                            json!({ "field": error.field })
                        },
                    },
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

fn is_file_json_route(handler: HostHandler) -> bool {
    matches!(
        handler,
        HostHandler::FileGet | HostHandler::FileDelete | HostHandler::FileExpose
    )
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

/// A read carries its input directly. A write carries its input under `value`.
fn request_element(
    payload: Value,
    read: bool,
    file_json_route: bool,
) -> Option<(Option<Value>, Value)> {
    let Value::Array(request_elements) = payload else {
        return None;
    };
    let [mut element] = <[Value; 1]>::try_from(request_elements).ok()?;
    if file_json_route {
        if read {
            return Some((None, element));
        }
        let request_id = element
            .get_mut("request_id")
            .map_or(Value::Null, Value::take);
        let value = element.get_mut("value").map_or(Value::Null, Value::take);
        return Some((Some(request_id), value));
    }
    let Value::Object(mut element) = element else {
        return None;
    };
    if read {
        return Some((None, Value::Object(element)));
    }
    let Some(Value::String(request_id)) = element.remove("request_id") else {
        return None;
    };
    let value = element
        .remove("value")
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    (element.is_empty() && !request_id.is_empty() && value.is_object())
        .then_some((Some(Value::String(request_id)), value))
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
        let read = attachment.route.type_.is_read();
        let Some((request_id, input)) =
            request_element(payload, read, is_file_json_route(attachment.route.handler))
        else {
            return Err(DeliveryError::InvalidPayload);
        };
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
        // The outcome echoes the request ID on writes.
        let outcome = |member: &str, value: Value| {
            let mut request_element = serde_json::Map::new();
            if let Some(request_id) = request_id {
                request_element.insert("request_id".to_owned(), request_id);
            }
            request_element.insert(member.to_owned(), value);
            Ok(Value::Array(vec![Value::Object(request_element)]).to_string())
        };
        match result {
            Ok(result) => outcome("value", result),
            Err(Refusal::Declared { code, detail }) => {
                let mut error = serde_json::Map::new();
                error.insert("code".to_owned(), json!(code));
                error.insert("detail".to_owned(), detail);
                outcome("error", Value::Object(error))
            }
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
    pub async fn http(
        &self,
        routing: &wamn_engine::ingress::IngressRouting,
        workflow: &Workflow,
        workload: &str,
        request: hyper::Request<wasmtime_wasi_http::WasiBody>,
    ) -> hyper::Response<wasmtime_wasi_http::WasiBody> {
        use http_body_util::BodyExt as _;
        let answer = |status: u16, body: Value| {
            let body = http_body_util::Full::new(bytes::Bytes::from(body.to_string()))
                .map_err(|never| match never {})
                .boxed_unsync();
            let mut response = hyper::Response::new(body);
            *response.status_mut() =
                hyper::StatusCode::from_u16(status).expect("native HTTP status");
            response.headers_mut().insert(
                "content-type",
                hyper::header::HeaderValue::from_static("application/json"),
            );
            response.headers_mut().insert(
                "cache-control",
                hyper::header::HeaderValue::from_static("no-store"),
            );
            response
        };
        let Some((id, attachment)) = HostRouteSet::App.attachments().find(|(_, attachment)| {
            attachment.definition["route"]["path"].as_str() == Some(request.uri().path())
        }) else {
            return answer(404, json!({"error":{"code":"route-not-found"}}));
        };
        if attachment.route.type_.http_method() != request.method().as_str() {
            return answer(405, json!({"error":{"code":"method-not-allowed"}}));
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
        let mut body = request.into_body();
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                return answer(400, json!({"error":{"code":"invalid-body"}}));
            };
            if let Ok(data) = frame.into_data() {
                if bytes.len().saturating_add(data.len()) > HOST_ROUTE_BODY_LIMIT {
                    return answer(413, json!({"error":{"code":"body-too-large"}}));
                }
                bytes.extend_from_slice(&data);
            }
        }
        let authentication = routing
            .authenticate_policy(
                &self.project_env_key,
                id,
                wamn_app::ingress::RoutePolicy {
                    policy: &attachment.auth_policy,
                },
                &headers,
                &bytes,
            )
            .await;
        let caller = match authentication {
            Ok(caller) => caller,
            Err(error) => return answer(error.status, json!({"error":{"code":error.code}})),
        };
        let file_json_route = is_file_json_route(attachment.route.handler);
        let authorized = resolve_authorized_host_route(HostRouteSet::App, id, caller.as_ref());
        if file_json_route {
            if caller.is_none() {
                return answer(401, json!({"error":{"code":"unauthorized"}}));
            }
            if !matches!(authorized, Some(Ok(_))) {
                return answer(403, json!({"error":{"code":"permission-denied"}}));
            }
        }
        let payload = if read {
            let parsed = wamn_routes::read_query::decode_read_query(&query);
            match parsed {
                Ok(input) => json!([input]),
                Err(_) => return answer(400, json!({"error":{"code":"invalid-query"}})),
            }
        } else {
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(input) => input,
                Err(_) => return answer(400, json!({"error":{"code":"malformed-json"}})),
            }
        };
        let outcome = match authorized {
            Some(Ok(attachment)) => {
                let caller = caller.expect("a resolved host route has its caller");
                self.deliver(workflow, workload, attachment, payload, caller)
                    .await
            }
            Some(Err(error)) => Err(error),
            None => Err(DeliveryError::SourceNotFound),
        };
        match outcome {
            Ok(body) => match serde_json::from_str(&body) {
                Ok(body) => answer(200, body),
                Err(_) => answer(503, json!({"error":{"code":"execution-failed"}})),
            },
            Err(DeliveryError::InvalidPayload) if file_json_route => {
                answer(400, json!({"error":{"code":"invalid-input"}}))
            }
            Err(DeliveryError::ExecutionFailed) if file_json_route => {
                answer(503, json!({"error":"file_unavailable"}))
            }
            Err(DeliveryError::PermissionDenied(denial)) => answer(
                403,
                json!({"error":{"code":"permission-denied", "operation": denial.operation}}),
            ),
            _ => answer(503, json!({"error":{"code":"execution-failed"}})),
        }
    }
}
