//! HTTP adapter from released route data to typed application invocation.
#![cfg(any(target_arch = "wasm32", test))]
#![cfg_attr(target_arch = "wasm32", expect(unsafe_code, reason = "wit-bindgen"))]

use serde_json::Value;
#[cfg(target_arch = "wasm32")]
use wamn_routes::route_http::detailed_error_response;
use wamn_routes::route_http::{
    HttpResponse, ReadCache, SchemaInvalid, body_limit, body_too_large_response, error_response,
    normalize_method, parse_body, schema_error, split_target, validate_read_limits,
};

use bindings::wamn::ingress::routing::{AuthRejection, Header};

/// Cheap request metadata available before reading the body.
#[derive(Debug, Clone)]
struct RequestHead {
    method: String,
    authority: String,
    target: String,
    headers: Vec<Header>,
}

use wamn_routes::http_route_data::RouteDefinition;

/// Trace context forwarded unchanged to component execution.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TraceContext {
    traceparent: String,
    tracestate: Option<String>,
}

/// One request to the released application operation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OperationRequest<Caller> {
    payload: String,
    reads_changes: bool,
    caller: Option<Caller>,
    trace: Option<TraceContext>,
    /// The conditional read tag compared by the entry.
    if_none_match: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BodyReadError;

impl std::fmt::Display for BodyReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("request body read failed")
    }
}

impl std::error::Error for BodyReadError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProviderError;

impl std::fmt::Display for ProviderError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ingress route provider failed")
    }
}

impl std::error::Error for ProviderError {}

/// Incremental request-body source. A read error prevents invocation.
trait BodyReader {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, BodyReadError>;
}

/// All external authority behind the thin adapter.
///
/// Routing returns definitions, authentication applies the selected policy,
/// and invocation calls the typed operation through the host.
trait Backend {
    type AuthenticatedCaller;

    async fn lookup(
        &mut self,
        method: &str,
        path: &str,
    ) -> Result<Option<RouteDefinition>, ProviderError>;
    async fn authenticate(
        &mut self,
        route: &RouteDefinition,
        headers: &[Header],
        body: &[u8],
    ) -> Result<Option<Self::AuthenticatedCaller>, AuthRejection>;
    async fn finish(&mut self, caller: Self::AuthenticatedCaller, status: u16);
    fn validate_input(
        &mut self,
        route: &RouteDefinition,
        payload: &str,
    ) -> Result<(), SchemaInvalid>;
    async fn invoke(
        &mut self,
        route: &RouteDefinition,
        request: OperationRequest<&Self::AuthenticatedCaller>,
    ) -> HttpResponse;
}

/// Adapt one HTTP request without accessing graph or run-state storage.
async fn handle_request(
    backend: &mut impl Backend,
    body: &mut impl BodyReader,
    head: &RequestHead,
) -> HttpResponse {
    let mut caller = None;
    let response = try_handle(backend, body, head, &mut caller)
        .await
        .unwrap_or_else(|response| response);
    if let Some(caller) = caller {
        backend.finish(caller, response.status).await;
    }
    response
}

async fn try_handle<B: Backend>(
    backend: &mut B,
    body: &mut impl BodyReader,
    head: &RequestHead,
    caller: &mut Option<B::AuthenticatedCaller>,
) -> Result<HttpResponse, HttpResponse> {
    let method =
        normalize_method(&head.method).ok_or_else(|| error_response(405, "method-not-allowed"))?;
    let authority = &head.authority;
    if authority.is_empty() || authority.contains('/') || authority.chars().any(char::is_whitespace)
    {
        return Err(error_response(400, "invalid-authority"));
    }
    let (path, _query) =
        split_target(&head.target).ok_or_else(|| error_response(400, "invalid-target"))?;
    if method == "HEAD" && path == "/api/health" {
        return Ok(HttpResponse {
            status: 204,
            body: Vec::new(),
            retry_after_ms: None,
            read: None,
        });
    }
    let mut route = backend
        .lookup(&method, path)
        .await
        .map_err(|_| error_response(503, "routing-provider-failed"))?
        .ok_or_else(|| error_response(404, "route-not-found"))?;
    let body_limit = body_limit(&route);
    let signed_body = if route.requires_body_signature() {
        Some(read_bounded(body, body_limit).await?)
    } else {
        None
    };
    *caller = backend
        .authenticate(
            &route,
            &head.headers,
            signed_body.as_deref().unwrap_or_default(),
        )
        .await
        .map_err(|rejection| rejection_response(&rejection))?;

    let raw_body = match signed_body {
        Some(bytes) => bytes,
        None => read_bounded(body, body_limit).await?,
    };
    let body_json = parse_body(&method, &head.target, &raw_body)?;
    let payload = body_json.to_string();
    backend
        .validate_input(&route, &payload)
        .map_err(schema_error)?;
    let reads_changes = is_changes_read(&route, &body_json);
    let cache_control = route.cache_control.take().map(|value| {
        if reads_changes {
            changes_cache_control(&value)
        } else {
            value
        }
    });
    let trace = trace_context(&head.headers);
    let if_none_match = (method == "GET")
        .then(|| header_values(&head.headers, "if-none-match").join(", "))
        .filter(|value| !value.is_empty());
    let request = OperationRequest {
        payload,
        reads_changes,
        caller: caller.as_ref(),
        trace,
        if_none_match,
    };
    let mut response = backend.invoke(&route, request).await;
    if matches!(response.status, 200 | 304) {
        let read = response.read.get_or_insert_with(|| {
            Box::new(ReadCache {
                cache_control: None,
                etag: None,
            })
        });
        read.cache_control = cache_control;
    } else {
        response.read = None;
    }
    Ok(response)
}

/// Whether a list read requests changes since a cursor.
fn is_changes_read(route: &RouteDefinition, input: &Value) -> bool {
    route.supports_changes
        && input
            .get(0)
            .and_then(|request_element| request_element.get("changes"))
            .is_some_and(Value::is_object)
}

/// Cache-Control keeps the list's target and requires revalidation on every read.
/// The weak ETag returns a 304 when the cursor stays the same.
fn changes_cache_control(list: &str) -> String {
    let target = list.split(',').next().unwrap_or(list).trim();
    format!("{target}, no-cache")
}

async fn read_bounded(body: &mut impl BodyReader, limit: usize) -> Result<Vec<u8>, HttpResponse> {
    let mut bytes = Vec::new();
    while let Some(chunk) = body
        .next_chunk()
        .await
        .map_err(|_| error_response(400, "body-read-failed"))?
    {
        let next = bytes
            .len()
            .checked_add(chunk.len())
            .ok_or_else(|| body_too_large_response(limit))?;
        if next > limit {
            return Err(body_too_large_response(limit));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn header_values(headers: &[Header], name: &str) -> Vec<String> {
    headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(name))
        .map(|header| header.value.clone())
        .collect()
}

fn trace_context(headers: &[Header]) -> Option<TraceContext> {
    header_values(headers, "traceparent")
        .into_iter()
        .next()
        .map(|traceparent| TraceContext {
            traceparent,
            tracestate: header_values(headers, "tracestate").into_iter().next(),
        })
}

fn rejection_response(rejection: &AuthRejection) -> HttpResponse {
    let mut response = error_response(rejection.status, &rejection.code);
    if rejection.code.is_empty() {
        response.body.clear();
    }
    response
}

#[cfg(target_arch = "wasm32")]
mod guest;

mod entry_response;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

#[allow(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]
mod bindings;
