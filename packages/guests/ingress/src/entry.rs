//! Calls the typed application through host invocation authority.

use serde_json::{Value, json};

use crate::entry_response::boundary;

use super::bindings::wamn::ingress::routing::AuthenticatedCaller;
use super::bindings::wamn::node::types::{NodeContext, NodeError};
use super::bindings::wamn::operation::operation;
use crate::{HttpResponse, OperationRequest, ReadCache, detailed_error_response, error_response};
use wamn_routes::http_route_data::{EtagType, RouteDefinition};

pub(super) async fn invoke(
    route: &RouteDefinition,
    request: OperationRequest<AuthenticatedCaller>,
) -> HttpResponse {
    let mut etag = None;
    let mut response = execute(route, request, &mut etag)
        .await
        .unwrap_or_else(|response| response);
    if matches!(response.status, 200 | 304) {
        response.read = Some(Box::new(ReadCache {
            cache_control: None,
            etag,
        }));
    }
    response
}

fn list_etag(route: &RouteDefinition, position: Option<String>) -> Option<String> {
    let inputs = route.etag_inputs.as_ref()?;
    let EtagType::List(relations) = &inputs.type_ else {
        return None;
    };
    let position = position?;
    let relations = relations
        .iter()
        .map(|relation| json!([relation.schema, relation.name]))
        .collect::<Vec<_>>();
    Some(format!(
        "W/\"{}\"",
        tag_digest(&json!(["list", inputs.release, relations, position]))
    ))
}

async fn execute(
    route: &RouteDefinition,
    request: OperationRequest<AuthenticatedCaller>,
    etag: &mut Option<String>,
) -> Result<HttpResponse, HttpResponse> {
    let deadline = super::bindings::wasi::clocks::monotonic_clock::now()
        .saturating_add(route.operation_deadline_ms.saturating_mul(1_000_000));
    let operation_id = &route.sealed_operation_id;
    let caller = request.caller.as_ref();
    if route.idempotency_rule.is_some() {
        let outcome = operation::invoke_write(
            caller,
            route.attachment_id.clone(),
            operation_id.clone(),
            context(&request, remaining_ms(deadline)),
            request.payload,
        )
        .await
        .map_err(|error| boundary(&error, operation_id))?;
        return Ok(match outcome {
            Ok(payload) => response(200, payload),
            Err(NodeError::RateLimited(limited))
                if limited.detail.code.as_deref() == Some("retry") =>
            {
                crate::entry_response::retry(limited.retry_after_ms)
            }
            Err(error) => node_failure(error),
        });
    }
    let input: Value =
        serde_json::from_str(&request.payload).map_err(|_| error_response(400, "invalid-input"))?;
    operation::authorize(caller, operation_id.clone())
        .await
        .map_err(|error| boundary(&error, operation_id))?;
    // A changes read takes its tag from the returned cursor and needs no WAL position.
    let reads_changes = crate::is_changes_read(&input);
    let result = read_call(
        operation_id,
        context(&request, remaining_ms(deadline)),
        input.to_string(),
        wants_list_etag(route) && !reads_changes,
    )
    .await;
    match result {
        Ok((result, wal_position)) => {
            *etag = if reads_changes {
                changes_etag(route, &result)
            } else {
                list_etag(route, wal_position)
            };
            operation::finish_read()
                .await
                .map_err(|error| boundary(&error, operation_id))?;
            if let Some(inputs) = &route.etag_inputs
                && let EtagType::Get(field) = &inputs.type_
                && let Some(request_elements) = result.as_array()
                && let [request_element] = request_elements.as_slice()
                && let Some(revision) = request_element
                    .get("value")
                    .and_then(|value| value.get(field))
                && (revision.is_number() || revision.is_string())
            {
                *etag = Some(format!(
                    "\"{}\"",
                    tag_digest(&json!(["get", inputs.release, revision]))
                ));
            }
            if matches_tag(&request, etag.as_deref()) {
                return Ok(response(304, String::new()));
            }
            Ok(response(
                200,
                operation::sign_result(result.to_string())
                    .await
                    .map_err(|_| error_response(503, "execution-failed"))?,
            ))
        }
        Err(error) => {
            operation::finish_read()
                .await
                .map_err(|error| boundary(&error, operation_id))?;
            Ok(node_failure(error))
        }
    }
}

fn remaining_ms(deadline: u64) -> u64 {
    deadline
        .saturating_sub(super::bindings::wasi::clocks::monotonic_clock::now())
        .div_ceil(1_000_000)
}

fn context(request: &OperationRequest<AuthenticatedCaller>, deadline_ms: u64) -> NodeContext {
    NodeContext {
        graph_id: String::new(),
        graph_version: 0,
        node_id: String::new(),
        delivery_id: String::new(),
        input_port: None,
        occurrence: 0,
        traceparent: request
            .trace
            .as_ref()
            .map(|trace| trace.traceparent.clone()),
        tracestate: request
            .trace
            .as_ref()
            .and_then(|trace| trace.tracestate.clone()),
        deadline_ms: Some(deadline_ms),
        config: "null".into(),
    }
}

/// The weak ETag of a changes response comes from its cursor. An empty
/// result returns the same cursor, so it keeps the ETag.
fn changes_etag(route: &RouteDefinition, result: &Value) -> Option<String> {
    let inputs = route.etag_inputs.as_ref()?;
    let [outcome] = result.as_array()?.as_slice() else {
        return None;
    };
    let cursor = outcome.get("value")?.get("next_cursor")?.as_str()?;
    Some(format!(
        "W/\"{}\"",
        tag_digest(&json!(["changes", inputs.release, cursor]))
    ))
}

fn wants_list_etag(route: &RouteDefinition) -> bool {
    route
        .etag_inputs
        .as_ref()
        .is_some_and(|inputs| matches!(inputs.type_, EtagType::List(_)))
}

async fn read_call(
    id: &str,
    context: NodeContext,
    input: String,
    want_wal: bool,
) -> Result<(Value, Option<String>), NodeError> {
    let decode = |text: &str| {
        serde_json::from_str(text).map_err(|_| {
            NodeError::Terminal(super::bindings::wamn::node::types::ErrorDetail {
                code: Some("internal_error".into()),
                message: "operation returned invalid JSON".into(),
            })
        })
    };
    let emission = operation::invoke(id.to_owned(), context, input).await?;
    let position = if want_wal {
        operation::wal_position().await.ok()
    } else {
        None
    };
    decode(&emission.payload).map(|value| (value, position))
}

fn node_failure(error: NodeError) -> HttpResponse {
    let (status, code, detail) = match error {
        NodeError::InvalidInput(detail) => (400, "invalid-input", detail),
        NodeError::Terminal(detail) => (500, "terminal", detail),
        NodeError::Retryable(detail) => (500, "retry-exhausted", detail),
        NodeError::RateLimited(limited) => (500, "retry-exhausted", limited.detail),
        NodeError::Cancelled => return error_response(503, "execution-cancelled"),
    };
    detailed_error_response(
        status,
        detail.code.as_deref().unwrap_or(code),
        Some(&detail.message),
        None,
    )
}

fn response(status: u16, body: String) -> HttpResponse {
    HttpResponse {
        status,
        body: body.into_bytes(),
        retry_after_ms: None,
        read: None,
    }
}

fn tag_digest(value: &Value) -> String {
    wamn_digest::canonical_json_sha256(value).hex()[..32].to_owned()
}

fn matches_tag(request: &OperationRequest<AuthenticatedCaller>, tag: Option<&str>) -> bool {
    let (Some(value), Some(tag)) = (&request.if_none_match, tag) else {
        return false;
    };
    value.split(',').any(|value| {
        value.trim() == "*" || value.trim().trim_start_matches("W/") == tag.trim_start_matches("W/")
    })
}
