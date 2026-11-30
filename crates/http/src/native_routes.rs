//! HTTP request handling for the native host route sets.

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, combinators::UnsyncBoxBody};
use hyper::{Request, Response};
use serde_json::{Value, json};
use wamn_app::ingress::{self, AuthRejection, AuthenticatedCaller, Header};
use wamn_app::native_routes::{
    DeliveryError, DeliveryOutcome, PERMISSION_DENIED, http_result, refusal_body,
    resolve_authorized_host_route,
};
use wamn_package::canonical_name::CanonicalName;
use wamn_routes::{HOST_ROUTE_BODY_LIMIT, HostAttachment, HostRouteSet, read_query};

/// Admit and deliver one native JSON route request.
pub async fn respond<E>(
    routes: HostRouteSet,
    request: Request<UnsyncBoxBody<Bytes, E>>,
    authenticate: impl AsyncFnOnce(
        &CanonicalName,
        &HostAttachment,
        &[Header],
        &[u8],
    ) -> Result<Option<AuthenticatedCaller>, AuthRejection>,
    deliver: impl AsyncFnOnce(
        &HostAttachment,
        Value,
        AuthenticatedCaller,
    ) -> Result<DeliveryOutcome, DeliveryError>,
) -> Response<UnsyncBoxBody<Bytes, E>> {
    let (parts, mut body) = request.into_parts();
    let Some((id, attachment)) = routes.attachments().find(|(_, attachment)| {
        attachment.definition["route"]["path"].as_str() == Some(parts.uri.path())
    }) else {
        return json_response(404, &refusal_body("route-not-found"));
    };
    if attachment.definition["route"]["method"].as_str() != Some(parts.method.as_str()) {
        return json_response(405, &refusal_body("method-not-allowed"));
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
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else {
            return json_response(400, &refusal_body("invalid-body"));
        };
        if let Ok(data) = frame.into_data() {
            if bytes.len().saturating_add(data.len()) > HOST_ROUTE_BODY_LIMIT {
                return json_response(413, &refusal_body("body-too-large"));
            }
            bytes.extend_from_slice(&data);
        }
    }
    let caller = match authenticate(id, attachment, &headers, &bytes).await {
        Ok(caller) => caller,
        Err(error) => return json_response(error.status, &refusal_body(&error.code)),
    };
    let authorized = resolve_authorized_host_route(routes, id, caller.as_ref());
    // File routes refuse missing callers before they decode the request.
    if attachment.route.handler.is_file_json() {
        if caller.is_none() {
            let error = ingress::unauthorized();
            return json_response(error.status, &refusal_body(&error.code));
        }
        if !matches!(authorized, Some(Ok(_))) {
            return json_response(403, &refusal_body(PERMISSION_DENIED));
        }
    }
    let payload = if attachment.route.type_.is_read() {
        match read_query::decode_read_query(parts.uri.query().unwrap_or_default()) {
            Ok(input) => json!([input]),
            Err(_) => return json_response(400, &refusal_body("invalid-query")),
        }
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(input) => input,
            Err(_) => return json_response(400, &refusal_body("malformed-json")),
        }
    };
    let outcome = match authorized {
        Some(Ok(attachment)) => {
            let caller = caller.expect("a resolved host route has its caller");
            deliver(attachment, payload, caller).await
        }
        Some(Err(error)) => Err(error),
        None => Err(DeliveryError::SourceNotFound),
    };
    let (status, body) = http_result(attachment, outcome);
    json_response(status, &body)
}

/// Send a JSON response that clients and intermediaries must not cache.
pub fn json_response<E>(status: u16, value: &Value) -> Response<UnsyncBoxBody<Bytes, E>> {
    Response::builder()
        .status(status)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .header(hyper::header::CACHE_CONTROL, "no-store")
        .body(
            Full::new(Bytes::from(value.to_string()))
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
        .expect("native JSON response has a valid HTTP status")
}
