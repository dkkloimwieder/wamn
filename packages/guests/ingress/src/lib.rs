//! HTTP adapter from released route data to typed application invocation.
#![cfg(any(target_arch = "wasm32", test))]
#![cfg_attr(target_arch = "wasm32", expect(unsafe_code, reason = "wit-bindgen"))]

use serde::Serialize;
use serde_json::{Map, Value, json};

use bindings::wamn::ingress::routing::{AuthRejection, Header};

/// Cheap request metadata available before reading the body.
#[derive(Debug, Clone)]
struct RequestHead {
    method: String,
    authority: String,
    target: String,
    headers: Vec<Header>,
}

use wamn_routes::http_route_data::{PageLimit, PageLimitType, RouteDefinition};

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
    caller: Option<Caller>,
    trace: Option<TraceContext>,
    /// The conditional read tag compared by the entry.
    if_none_match: Option<String>,
}

/// A bounded HTTP response produced by the adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HttpResponse {
    retry_after_ms: Option<u64>,
    status: u16,
    body: Vec<u8>,
    /// The cache facts of a read that responded or was not modified. None is
    /// `no-store` with no ETag. This field uses a `Box` because most responses
    /// carry no cache data.
    read: Option<Box<ReadCache>>,
}

/// The cache facts of one read response.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReadCache {
    /// The Cache-Control value that the host derived for the route. None is
    /// `no-store`.
    cache_control: Option<String>,
    /// The ETag that the host derived for the read.
    etag: Option<String>,
}

impl HttpResponse {
    /// The cache headers of this response. A successful read sends the value
    /// that the host derived for its route and varies on the caller's
    /// credentials. Every other response is `no-store`. A read with an ETag
    /// also sends it.
    #[must_use]
    fn cache_headers(&self) -> Vec<(&'static str, String)> {
        let read = self.read.as_deref();
        let mut headers = match read.and_then(|read| read.cache_control.as_ref()) {
            Some(value) => vec![
                ("cache-control", value.clone()),
                ("vary", "Authorization, Cookie".to_string()),
            ],
            None => vec![("cache-control", "no-store".to_string())],
        };
        if let Some(ms) = self.retry_after_ms {
            headers.push(("retry-after", ms.div_ceil(1000).to_string()));
        }
        if let Some(etag) = read.and_then(|read| read.etag.as_ref()) {
            headers.push(("etag", etag.clone()));
        }
        headers
    }
}

#[derive(Serialize)]
struct ErrorEnvelope<T> {
    error: T,
}

/// Maximum raw body size before applying a smaller route limit.
const BODY_BYTES: usize = 1024 * 1024;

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

/// The payload failed route input validation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SchemaInvalid {
    /// The RFC 6901 pointer to the offending value. An empty string points to the root.
    pointer: String,
}

impl SchemaInvalid {
    /// Read the pointer from the refusal.
    #[must_use]
    fn from_refusal(refusal: String) -> Self {
        Self { pointer: refusal }
    }
}

impl std::fmt::Display for SchemaInvalid {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("route input schema refused the payload")
    }
}

impl std::error::Error for SchemaInvalid {}

fn validate_read_limits(route: &RouteDefinition, payload: &str) -> Result<(), SchemaInvalid> {
    let Some(limits) = &route.read_limits else {
        return Ok(());
    };
    let input: Value =
        serde_json::from_str(payload).map_err(|_| SchemaInvalid::from_refusal(String::new()))?;
    for (index, request_element) in input.as_array().into_iter().flatten().enumerate() {
        if let Some(page) = &limits.page_limit
            && let Some(limit) = request_element.get("limit")
            && !accepts_page_limit(page, limit)
        {
            return Err(SchemaInvalid::from_refusal(format!("/{index}/limit")));
        }
        for band in &limits.band_starts {
            let value = request_element
                .get("filter")
                .and_then(|filter| filter.get(&band.field));
            if (band.required || value.is_some())
                && value.and_then(|value| value.get("min")).is_none()
            {
                let field = band.field.replace('~', "~0").replace('/', "~1");
                return Err(SchemaInvalid::from_refusal(format!(
                    "/{index}/filter/{field}"
                )));
            }
        }
    }
    Ok(())
}

fn accepts_page_limit(page: &PageLimit, value: &Value) -> bool {
    if value.is_null() {
        return page.nullable;
    }
    let value = match page.wire_type {
        PageLimitType::Integer => value.as_u64(),
        PageLimitType::DecimalString => value.as_str().and_then(|text| {
            if !text.as_bytes().first().is_some_and(u8::is_ascii_digit)
                || (text.len() > 1 && text.starts_with('0'))
            {
                return None;
            }
            text.parse().ok()
        }),
    };
    value.is_some_and(|limit| {
        page.minimum
            .is_none_or(|minimum| limit >= u64::from(minimum))
            && page
                .maximum
                .is_none_or(|maximum| limit <= u64::from(maximum))
    })
}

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
    let body_limit = usize::try_from(route.body_limit)
        .unwrap_or(usize::MAX)
        .min(BODY_BYTES);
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
    let body_json = if method == "GET" {
        // A read carries its one request element in the query string, in the one
        // canonical encoding (docs/architecture/execution.md).
        read_query_request_element(&head.target)?
    } else if raw_body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&raw_body).map_err(|_| error_response(400, "malformed-json"))?
    };
    let payload = body_json.to_string();
    backend
        .validate_input(&route, &payload)
        .map_err(|refusal| {
            detailed_error_response(
                400,
                "schema-invalid",
                None,
                Some(json!({ "pointer": refusal.pointer })),
            )
        })?;
    let cache_control = route.cache_control.take().map(|value| {
        if is_changes_read(&body_json) {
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
fn is_changes_read(input: &Value) -> bool {
    input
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

/// The longest request target a read accepts, path and query together.
const READ_TARGET_BYTES: usize = 8 * 1024;

/// The one request element of a read, as the list of one request element that the route
/// input schema describes.
fn read_query_request_element(target: &str) -> Result<Value, HttpResponse> {
    if target.len() > READ_TARGET_BYTES {
        return Err(error_response(400, "invalid-target"));
    }
    let query = target.split_once('?').map_or("", |(_, query)| query);
    let request_element = wamn_routes::read_query::decode_read_query(query)
        .map_err(|_| error_response(400, "invalid-target"))?;
    Ok(Value::Array(vec![Value::Object(request_element)]))
}

fn normalize_method(method: &str) -> Option<String> {
    let normalized = method.to_ascii_uppercase();
    (!normalized.is_empty()
        && normalized
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte == b'-'))
    .then_some(normalized)
}

fn split_target(target: &str) -> Option<(&str, &str)> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    path.starts_with('/').then_some((path, query))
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

fn detailed_error_response(
    status: u16,
    code: &str,
    message: Option<&str>,
    data: Option<Value>,
) -> HttpResponse {
    let mut error = Map::from_iter([("code".to_string(), Value::String(code.to_string()))]);
    if let Some(message) = message {
        error.insert("message".to_string(), Value::String(message.to_string()));
    }
    if let Some(data) = data {
        error.insert("data".to_string(), data);
    }
    HttpResponse {
        retry_after_ms: None,
        read: None,
        status,
        body: serde_json::to_vec(&ErrorEnvelope {
            error: Value::Object(error),
        })
        .unwrap_or_default(),
    }
}

fn error_response(status: u16, code: &str) -> HttpResponse {
    detailed_error_response(status, code, None, None)
}
fn body_too_large_response(limit: usize) -> HttpResponse {
    detailed_error_response(
        413,
        "body-too-large",
        Some("request body exceeds its limit"),
        Some(json!({"maximum": limit})),
    )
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
