//! HTTP request handling for the native host route sets.

use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited, combinators::UnsyncBoxBody};
use hyper::{Request, Response};
use serde_json::{Value, json};
use wamn_app::ingress::{self, AuthRejection, AuthenticatedCaller, Header};
use wamn_app::native_routes::{
    self, DeliveryError, PERMISSION_DENIED, Refusal, http_result, refusal_body,
    resolve_authorized_host_route,
};
use wamn_package::canonical_name::CanonicalName;
use wamn_routes::{HOST_ROUTE_BODY_LIMIT, HostAttachment, HostRouteSet, read_query};

/// Time allowed to read a control request body after authentication.
pub const CONTROL_BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Admit and deliver one native JSON route request.
/// Control authenticates headers before it reads the body. App authentication can use the body.
pub async fn respond<E, D: TryInto<Value>>(
    routes: HostRouteSet,
    request: Request<UnsyncBoxBody<Bytes, E>>,
    authenticate: impl AsyncFnOnce(
        &CanonicalName,
        &HostAttachment,
        &[Header],
        &[u8],
    ) -> Result<Option<AuthenticatedCaller>, AuthRejection>,
    handle: impl AsyncFnOnce(
        &HostAttachment,
        AuthenticatedCaller,
        Option<&str>,
        Value,
    ) -> Result<Value, Refusal<D>>,
) -> Response<UnsyncBoxBody<Bytes, E>>
where
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let (parts, body) = request.into_parts();
    let Some((id, attachment)) = routes.attachment_by_path(parts.uri.path()) else {
        return error_response(404, "route-not-found");
    };
    if attachment.method() != parts.method.as_str() {
        return error_response(405, "method-not-allowed");
    }
    let headers: Vec<_> = parts
        .headers
        .iter()
        .filter_map(|(name, value)| {
            value.to_str().ok().map(|value| Header {
                name: name.to_string(),
                value: value.to_owned(),
            })
        })
        .collect();
    let (caller, authenticate_body, timeout) = match routes {
        HostRouteSet::Control => match authenticate(id, attachment, &headers, &[]).await {
            Ok(caller) => (caller, None, CONTROL_BODY_READ_TIMEOUT),
            Err(error) => return error_response(error.status, &error.code),
        },
        HostRouteSet::App => (None, Some(authenticate), wamn_app::MAX_HOST_CALL_DURATION),
    };
    let read = Limited::new(body, HOST_ROUTE_BODY_LIMIT).collect();
    let body = match tokio::time::timeout(timeout, read).await {
        Ok(body) => body,
        Err(_) if routes == HostRouteSet::Control => {
            return error_response(408, "deadline-elapsed");
        }
        Err(_) => return error_response(504, "deadline-elapsed"),
    };
    let bytes = match body {
        Ok(body) => body.to_bytes(),
        Err(error) if error.is::<LengthLimitError>() => {
            return error_response(413, "body-too-large");
        }
        Err(_) => return error_response(400, "invalid-body"),
    };
    let caller = match authenticate_body {
        Some(authenticate) => match authenticate(id, attachment, &headers, &bytes).await {
            Ok(caller) => caller,
            Err(error) => return error_response(error.status, &error.code),
        },
        None => caller,
    };
    let authorized = resolve_authorized_host_route(routes, id, caller.as_ref());
    // File routes refuse missing callers before they decode the request.
    if attachment.route.operation.is_file_json() {
        if caller.is_none() {
            let error = ingress::unauthorized();
            return error_response(error.status, &error.code);
        }
        if !matches!(authorized, Some(Ok(_))) {
            return error_response(403, PERMISSION_DENIED);
        }
    }
    let payload = if attachment.method() == "GET" {
        match read_query::decode_read_query(parts.uri.query().unwrap_or_default()) {
            Ok(input) => json!([input]),
            Err(_) => return error_response(400, "invalid-query"),
        }
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(input) => input,
            Err(_) => return error_response(400, "malformed-json"),
        }
    };
    let outcome = match authorized {
        Some(Ok(attachment)) => {
            let caller = caller.expect("a resolved host route has its caller");
            native_routes::serve(attachment, payload, caller, handle).await
        }
        Some(Err(error)) => Err(error),
        None => Err(DeliveryError::SourceNotFound),
    };
    let (status, body) = http_result(attachment, outcome);
    json_response(status, &body)
}

/// Send a JSON response that clients and intermediaries must not cache.
pub fn json_response<E>(status: u16, value: &Value) -> Response<UnsyncBoxBody<Bytes, E>> {
    response(status, value.to_string())
}

/// Send the native JSON error envelope.
pub fn error_response<E>(status: u16, code: &str) -> Response<UnsyncBoxBody<Bytes, E>> {
    json_response(status, &refusal_body(code))
}

/// Send an already serialized JSON response that clients must not cache.
pub fn response<E>(status: u16, json: impl Into<Bytes>) -> Response<UnsyncBoxBody<Bytes, E>> {
    Response::builder()
        .status(status)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .header(hyper::header::CACHE_CONTROL, "no-store")
        .body(
            Full::new(json.into())
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
        .expect("native JSON response has a valid HTTP status")
}
