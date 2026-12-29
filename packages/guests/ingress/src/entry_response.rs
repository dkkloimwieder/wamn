//! Request element response bodies shared by the guest and its native tests.

pub(crate) use wamn_routes::route_http::retry;

use serde_json::{Value, json};
use wamn_routes::http_route_data::{EtagType, RouteDefinition};

use crate::bindings::wamn::operation::operation;
use crate::{HttpResponse, error_response};

pub(crate) fn boundary(error: &operation::Refusal, id: &str) -> HttpResponse {
    match error {
        operation::Refusal::GrantDenied | operation::Refusal::InvalidCaller => {
            wamn_routes::route_http::permission_denied(id)
        }
        operation::Refusal::UnknownOperation => error_response(404, "operation-not-found"),
        _ => error_response(503, "execution-failed"),
    }
}

/// Both weak ETags include the release. A list response also uses the
/// relations and WAL position. A changes response uses the next cursor.
/// An empty changes result keeps the same cursor and ETag.
pub(crate) fn list_etag(
    route: &RouteDefinition,
    reads_changes: bool,
    result: &Value,
    position: Option<String>,
) -> Option<String> {
    let inputs = route.etag_inputs.as_ref()?;
    if reads_changes {
        let [outcome] = result.as_array()?.as_slice() else {
            return None;
        };
        let cursor = outcome.get("value")?.get("next_cursor")?.as_str()?;
        return Some(format!(
            "W/\"{}\"",
            tag_digest(&json!(["changes", inputs.release, cursor]))
        ));
    }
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

pub(crate) fn tag_digest(value: &Value) -> String {
    wamn_digest::canonical_json_sha256(value).hex()[..32].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_retry_reports_the_delay_and_rounds_the_header_up() {
        let response = retry(Some(1250));
        assert_eq!(response.status, 503);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["error"]["code"], "retry");
        assert_eq!(body["error"]["data"]["retry_after_ms"], 1250);
        assert!(
            response
                .cache_headers()
                .contains(&("retry-after", "2".into()))
        );
    }

    #[test]
    fn permission_refusals_identify_the_denied_operation() {
        let operation = "test:receipt/create@1.0.0";
        for refusal in [
            operation::Refusal::GrantDenied,
            operation::Refusal::InvalidCaller,
        ] {
            let response = boundary(&refusal, operation);
            assert_eq!(response.status, 403);
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["error"]["operation"].as_str(), Some(operation));
            assert!(response.read.is_none());
        }
    }
}
