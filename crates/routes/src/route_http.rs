//! Shared request checks and responses for application routes.
use crate::http_route_data::{PageLimit, PageLimitType, RouteDefinition};
use serde::Serialize;
use serde_json::{Map, Value, json};
/// A bounded HTTP response produced by the adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub retry_after_ms: Option<u64>,
    pub status: u16,
    pub body: Vec<u8>,
    /// The cache facts of a read that responded or was not modified. None is
    /// `no-store` with no ETag. This field uses a `Box` because most responses
    /// carry no cache data.
    pub read: Option<Box<ReadCache>>,
}

/// The cache facts of one read response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadCache {
    /// The Cache-Control value that the host derived for the route. None is
    /// `no-store`.
    pub cache_control: Option<String>,
    /// The ETag that the host derived for the read.
    pub etag: Option<String>,
}

impl HttpResponse {
    /// The cache headers of this response. A successful read sends the value
    /// that the host derived for its route and varies on the caller's
    /// credentials. Every other response is `no-store`. A read with an ETag
    /// also sends it.
    #[must_use]
    pub fn cache_headers(&self) -> Vec<(&'static str, String)> {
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
const BODY_BYTES: usize = crate::HOST_ROUTE_BODY_LIMIT;

/// The payload failed route input validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaInvalid {
    /// The RFC 6901 pointer to the offending value. An empty string points to the root.
    pub pointer: String,
}

impl SchemaInvalid {
    /// Read the pointer from the refusal.
    #[must_use]
    pub fn from_refusal(refusal: String) -> Self {
        Self { pointer: refusal }
    }
}

impl std::fmt::Display for SchemaInvalid {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("route input schema refused the payload")
    }
}

impl std::error::Error for SchemaInvalid {}

pub fn validate_read_limits(route: &RouteDefinition, payload: &str) -> Result<(), SchemaInvalid> {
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

/// The longest request target a read accepts, path and query together.
const READ_TARGET_BYTES: usize = 8 * 1024;

/// The one request element of a read, as the list of one request element that the route
/// input schema describes.
fn read_query_request_element(target: &str) -> Result<Value, HttpResponse> {
    if target.len() > READ_TARGET_BYTES {
        return Err(error_response(400, "invalid-target"));
    }
    let query = target.split_once('?').map_or("", |(_, query)| query);
    let request_element = crate::read_query::decode_read_query(query)
        .map_err(|_| error_response(400, "invalid-target"))?;
    Ok(Value::Array(vec![Value::Object(request_element)]))
}

pub fn normalize_method(method: &str) -> Option<String> {
    let normalized = method.to_ascii_uppercase();
    (!normalized.is_empty()
        && normalized
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte == b'-'))
    .then_some(normalized)
}

pub fn split_target(target: &str) -> Option<(&str, &str)> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    path.starts_with('/').then_some((path, query))
}
pub fn detailed_error_response(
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

pub fn error_response(status: u16, code: &str) -> HttpResponse {
    detailed_error_response(status, code, None, None)
}
pub fn body_too_large_response(limit: usize) -> HttpResponse {
    detailed_error_response(
        413,
        "body-too-large",
        Some("request body exceeds its limit"),
        Some(json!({"maximum": limit})),
    )
}

pub fn parse_body(method: &str, target: &str, raw_body: &[u8]) -> Result<Value, HttpResponse> {
    let body_json = if method == "GET" {
        // A read carries its one request element in the query string, in the one
        // canonical encoding (docs/architecture/execution.md).
        read_query_request_element(target)?
    } else if raw_body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(raw_body).map_err(|_| error_response(400, "malformed-json"))?
    };
    Ok(body_json)
}
pub fn body_limit(route: &RouteDefinition) -> usize {
    usize::try_from(route.body_limit)
        .unwrap_or(usize::MAX)
        .min(BODY_BYTES)
}
pub fn schema_error(refusal: SchemaInvalid) -> HttpResponse {
    detailed_error_response(
        400,
        "schema-invalid",
        None,
        Some(Value::Object(Map::from_iter([(
            "pointer".into(),
            Value::String(refusal.pointer),
        )]))),
    )
}
pub fn decode_read(payload: &str) -> Result<Value, HttpResponse> {
    serde_json::from_str(payload).map_err(|_| {
        detailed_error_response(
            500,
            "internal_error",
            Some("operation returned invalid JSON"),
            None,
        )
    })
}

pub fn response(status: u16, body: String) -> HttpResponse {
    HttpResponse {
        status,
        body: body.into_bytes(),
        retry_after_ms: None,
        read: None,
    }
}

pub fn retry(ms: Option<u64>) -> HttpResponse {
    let mut response = detailed_error_response(
        503,
        "retry",
        None,
        ms.map(|ms| json!({"retry_after_ms":ms})),
    );
    response.retry_after_ms = ms;
    response
}

pub fn permission_denied(operation: &str) -> HttpResponse {
    HttpResponse {
        retry_after_ms: None,
        read: None,
        status: 403,
        body: serde_json::to_vec(&json!({
            "error": { "code": "permission-denied", "operation": operation }
        }))
        .unwrap_or_default(),
    }
}

/// Both WIT generators produce distinct Rust types for the same node errors.
#[macro_export]
macro_rules! node_failure {
    ($error:expr,$ty:ident) => {{
        use $crate::route_http::{detailed_error_response, error_response};
        let (status, code, detail) = match $error {
            $ty::InvalidInput(detail) => (400, "invalid-input", detail),
            $ty::Terminal(detail) => (500, "terminal", detail),
            $ty::Retryable(detail) => (500, "retry-exhausted", detail),
            $ty::RateLimited(limited) => (500, "retry-exhausted", limited.detail),
            $ty::Cancelled => return error_response(503, "execution-cancelled"),
        };
        detailed_error_response(
            status,
            detail.code.as_deref().unwrap_or(code),
            Some(&detail.message),
            None,
        )
    }};
}
