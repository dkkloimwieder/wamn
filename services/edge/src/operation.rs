//! Platform and device calls use one operation boundary over the edge's durable store.

use crate::app::EdgeApp;
use crate::native_operation::{OperationCall, invoke_operation};
use crate::policy::EdgeFacts;
use crate::release::EdgeRelease;
use crate::store::{Claim as EdgeClaim, EdgeStore};
use crate::writes::Writes;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{authorize_registered_operation, bounded_node_deadline_ms};
use wamn_edge_document::ServingRoute;
use wamn_engine::entry_operation::operation::Refusal;
use wamn_engine::entry_operation::postgres_types::PgError;
use wamn_routes::route_http::{
    HttpResponse, body_limit, body_too_large_response, decode_read, error_response,
    normalize_method, parse_body, permission_denied, response, retry, schema_error, split_target,
    validate_read_limits,
};

use wamn_engine::operation::logged::{
    self, Claim, Entry, LoggedOperation, NodeOutcome, Settlement, SettlementError,
};
use wamn_engine::operation::node_types::{self, NodeError};
use wamn_package::canonical_name::CanonicalName;

#[derive(Debug)]
pub struct EdgeOperation {
    release: Arc<EdgeRelease>,
    app: Arc<EdgeApp>,
    store: EdgeStore,
    org: wamn_registry::OrgId,
    response_bytes: usize,
}

#[derive(Debug, Clone)]
struct AuthorizedCall {
    component: usize,
    envelope_maximum: u32,
    operation: CanonicalName,
    read: bool,
    /// The depth of the operation that made this call.
    depth: u32,
    caller: Option<AuthenticatedCaller>,
}

impl EdgeOperation {
    pub fn new(
        release: Arc<EdgeRelease>,
        app: Arc<EdgeApp>,
        store: EdgeStore,
        org: wamn_registry::OrgId,
        response_bytes: u64,
    ) -> Self {
        Self {
            release,
            app,
            store,
            org,
            response_bytes: usize::try_from(response_bytes).unwrap_or(usize::MAX),
        }
    }

    fn route(&self, attachment_id: &CanonicalName) -> Result<&ServingRoute, Refusal> {
        let manifest = self.release.release().manifest();
        let attachment = manifest
            .attachment(attachment_id)
            .ok_or(Refusal::UnknownOperation)?;
        manifest
            .route(
                &attachment.package_id,
                &attachment.component,
                &attachment.operation,
            )
            .ok_or(Refusal::UnknownOperation)
    }

    fn authorize(
        &self,
        caller: Option<AuthenticatedCaller>,
        route: &ServingRoute,
        platform: bool,
        depth: u32,
    ) -> Result<AuthorizedCall, Refusal> {
        let operation = &route.operation;
        let (component, fact) = self
            .release
            .components()
            .iter()
            .enumerate()
            .filter(|(_, component)| {
                component.target.package_id == route.package_id
                    && component.component == route.component
            })
            .find_map(|(index, component)| component.operation(operation).map(|fact| (index, fact)))
            .ok_or(Refusal::UnknownOperation)?;
        if platform && fact.registered_operation.is_none() {
            return Err(Refusal::GrantDenied);
        }
        authorize_registered_operation(caller.as_ref(), fact.registered_operation.as_ref())
            .map_err(|_| Refusal::GrantDenied)?;
        Ok(AuthorizedCall {
            component,
            envelope_maximum: fact
                .input_ports
                .first()
                .and_then(|port| port.schema.schema.get("maxItems"))
                .and_then(serde_json::Value::as_u64)
                .and_then(|maximum| u32::try_from(maximum).ok())
                .unwrap_or(wamn_package::manifest::ENVELOPE.maximum),
            operation: operation.clone(),
            read: route.type_.is_read(),
            depth,
            caller,
        })
    }

    async fn invoke(
        &self,
        authorized: AuthorizedCall,
        context: node_types::NodeContext,
        writes: Writes,
        input: &serde_json::Value,
    ) -> anyhow::Result<Result<node_types::Emission, node_types::NodeError>> {
        let deadline =
            Instant::now() + Duration::from_millis(bounded_node_deadline_ms(context.deadline_ms));
        let component = &self.release.components()[authorized.component];
        let publish = crate::topic::Caller {
            package: component.target.package_id.clone(),
            read: authorized.read,
            depth: authorized.depth,
            traceparent: context.traceparent.clone(),
            tracestate: context.tracestate.clone(),
        };
        invoke_operation(
            &self.app.native,
            OperationCall {
                component,
                operation: &authorized.operation,
                context,
                input,
                writes,
                publish,
                facts: EdgeFacts::entry(authorized.caller),
            },
            deadline,
        )
        .await
    }

    /// Admit and call the device operation once without an HTTP claim.
    pub(crate) async fn device_call(
        &self,
        caller: AuthenticatedCaller,
        key: &str,
        input: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let route = self
            .route(caller.attachment_id())
            .map_err(|error| anyhow::anyhow!("device attachment refused: {error:?}"))?;
        let authorized = self
            .authorize(Some(caller), route, false, 0)
            .map_err(|error| anyhow::anyhow!("device admission refused: {error:?}"))?;
        let context = node_types::NodeContext {
            graph_id: String::new(),
            graph_version: 0,
            node_id: String::new(),
            delivery_id: uuid::Uuid::new_v4().to_string(),
            input_port: None,
            occurrence: 0,
            traceparent: None,
            tracestate: None,
            deadline_ms: Some(wamn_app::MAX_HOST_CALL_MS),
            config: "null".into(),
        };
        let outcome = self
            .invoke(authorized, context, Writes::default(), input)
            .await?;
        let emission = match outcome {
            Ok(emission) => emission,
            Err(error) => {
                anyhow::bail!("device operation refused: {error:?}");
            }
        };
        let results: Vec<serde_json::Value> = serde_json::from_str(&emission.payload)?;
        anyhow::ensure!(
            results.len() == 1
                && results[0]["request_id"].as_str() == Some(key)
                && results[0].get("value").is_some()
                && results[0].get("error").is_none(),
            "device call returned no matching value"
        );
        Ok(())
    }
}

fn execution_error(operation: &str, error: &anyhow::Error) {
    // JSON type errors can quote a value from the operation result.
    let chain = std::fmt::from_fn(|f| {
        for (index, cause) in error.chain().enumerate() {
            if index != 0 {
                f.write_str(": ")?;
            }
            if let Some(json) = cause.downcast_ref::<serde_json::Error>() {
                write!(
                    f,
                    "JSON {:?} error at line {} column {}",
                    json.classify(),
                    json.line(),
                    json.column()
                )?;
            } else {
                write!(f, "{cause}")?;
            }
        }
        Ok(())
    });
    tracing::warn!(operation, error = %chain, "edge operation execution failed");
}

impl EdgeOperation {
    pub(crate) async fn platform_call(
        &self,
        role: &str,
        request: crate::calls::Call,
    ) -> Result<HttpResponse, HttpResponse> {
        let method = normalize_method(&request.method)
            .ok_or_else(|| error_response(405, "method-not-allowed"))?;
        let (path, _) =
            split_target(&request.target).ok_or_else(|| error_response(400, "invalid-target"))?;
        let definition = self
            .release
            .http_routes()
            .iter()
            .find(|d| d.method == method && d.path == path)
            .ok_or_else(|| error_response(404, "route-not-found"))?;
        let denied = || permission_denied(&definition.sealed_operation_id);
        let failed = || error_response(503, "execution-failed");
        let id = definition.attachment_id.parse().map_err(|error| {
            execution_error(&definition.sealed_operation_id, &anyhow::Error::from(error));
            failed()
        })?;
        let route = self.route(&id).map_err(|_| denied())?;
        let caller = AuthenticatedCaller::new(
            id,
            request.user,
            wamn_app::ingress::CredentialType::QueuedService,
            false,
            self.release
                .grants()
                .permissions(&[role])
                .iter()
                .map(|p| wamn_package::sealed_operation_reference(p).to_owned())
                .collect(),
            Some(role.into()),
        );
        let authorized = self
            .authorize(Some(caller), route, true, request.depth)
            .map_err(|_| denied())?;
        let limit = body_limit(definition);
        if request.body.len() > limit {
            return Err(body_too_large_response(limit));
        }
        let input = parse_body(&method, &request.target, &request.body)?;
        if definition.read_limits.is_some() {
            validate_read_limits(definition, &input.to_string()).map_err(schema_error)?;
        }
        let deadline = request.deadline;
        let context = node_types::NodeContext {
            graph_id: String::new(),
            graph_version: 0,
            node_id: String::new(),
            delivery_id: uuid::Uuid::new_v4().to_string(),
            input_port: None,
            occurrence: 0,
            traceparent: request.traceparent,
            tracestate: request.tracestate,
            deadline_ms: Some(remaining(deadline)),
            config: "null".into(),
        };
        let read = route.type_.is_read();
        let execution_failed = |error: anyhow::Error| {
            execution_error(route.operation.as_str(), &error);
            failed()
        };
        let result = if read {
            self.invoke(authorized, context, Writes::default(), &input)
                .await
                .map_err(execution_failed)?
        } else {
            let mut write = EdgeLogged {
                plugin: self,
                authorized: &authorized,
                context,
                deadline,
                claim: None,
                writes: Writes::default(),
            };
            logged::invoke(
                &mut write,
                &authorized.operation,
                &input,
                route.idempotency.as_deref(),
                Entry::Http {
                    deadline,
                    response_bytes: self.response_bytes,
                },
            )
            .await
            .map_err(execution_failed)?
            .map_err(|error| {
                // The edge store already logged the cause of a storage refusal.
                if !matches!(error, Refusal::Postgres(_)) {
                    tracing::warn!(operation = %route.operation, ?error, "edge operation execution failed");
                }
                failed()
            })?
        };
        match result {
            Ok(emission) if read => Ok(response(200, decode_read(&emission.payload)?.to_string())),
            Ok(emission) => Ok(response(200, emission.payload)),
            Err(NodeError::RateLimited(limited))
                if !read && limited.detail.code.as_deref() == Some("retry") =>
            {
                Ok(retry(limited.retry_after_ms))
            }
            Err(error) => Err(node_failure(error)),
        }
    }
}

fn node_failure(error: NodeError) -> HttpResponse {
    wamn_routes::node_failure!(error, NodeError)
}

fn remaining(deadline: Instant) -> u64 {
    u64::try_from(
        deadline
            .saturating_duration_since(Instant::now())
            .as_millis(),
    )
    .unwrap_or(wamn_app::MAX_HOST_CALL_MS)
}

struct EdgeLogged<'a> {
    plugin: &'a EdgeOperation,
    authorized: &'a AuthorizedCall,
    context: node_types::NodeContext,
    deadline: Instant,
    claim: Option<i64>,
    writes: Writes,
}

impl EdgeLogged<'_> {
    fn storage_error(&self, error: &anyhow::Error) -> PgError {
        tracing::warn!(operation = %self.authorized.operation, error = %format_args!("{error:#}"), "edge storage failed");
        PgError::QueryError(("58030".into(), error.to_string()))
    }
}

impl LoggedOperation for EdgeLogged<'_> {
    fn envelope_maximum(&self) -> Option<u32> {
        Some(self.authorized.envelope_maximum)
    }

    async fn claim(&mut self, key: &str, hash: Vec<u8>) -> Result<Claim, Refusal> {
        let claim = self
            .plugin
            .store
            .claim(&self.plugin.org, &self.authorized.operation, key, &hash)
            .await
            .map_err(|error| Refusal::Postgres(self.storage_error(&error)))?;
        Ok(match claim {
            EdgeClaim::New(id) => {
                self.claim = Some(id);
                self.writes = Writes::claimed();
                Claim::New
            }
            EdgeClaim::Finished(body) => Claim::Finished(body),
            EdgeClaim::InProgress => Claim::InProgress,
            EdgeClaim::OutcomeUnknown => Claim::OutcomeUnknown,
            EdgeClaim::Conflict => Claim::Conflict,
        })
    }

    async fn invoke(&mut self, element: &serde_json::Value) -> anyhow::Result<NodeOutcome> {
        let mut context = self.context.clone();
        context.delivery_id = uuid::Uuid::new_v4().to_string();
        context.deadline_ms = Some(remaining(self.deadline));
        self.plugin
            .invoke(
                self.authorized.clone(),
                context,
                self.writes.clone(),
                &serde_json::json!([element]),
            )
            .await
    }

    async fn settle(&mut self, settlement: Settlement) -> Result<(), SettlementError> {
        let id = self.claim.take().expect("the element holds a new claim");
        let begun = self.writes.close();
        if begun && !matches!(settlement, Settlement::Commit(_)) {
            let unknown = serde_json::to_string(&logged::unknown_outcome().expect("fixed error"))
                .expect("fixed error");
            self.plugin
                .store
                .complete(id, &unknown)
                .await
                .map_err(|error| SettlementError::Completion(self.storage_error(&error)))?;
            return Err(SettlementError::StoredUnknown);
        }
        match settlement {
            Settlement::Commit(payload) => self
                .plugin
                .store
                .complete(id, &payload)
                .await
                .map_err(|error| SettlementError::Completion(self.storage_error(&error))),
            Settlement::Rollback | Settlement::Abandon => self
                .plugin
                .store
                .release(id)
                .await
                .map_err(|error| Refusal::Postgres(self.storage_error(&error)).into()),
        }
    }
}
