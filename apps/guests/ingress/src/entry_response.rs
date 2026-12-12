//! Request element response bodies shared by the guest and its native tests.

use serde_json::json;

use crate::bindings::wamn::operation::operation;
use crate::{HttpResponse, error_response};

pub(crate) fn boundary(error: &operation::Refusal, id: &str) -> HttpResponse {
    match error {
        operation::Refusal::GrantDenied | operation::Refusal::InvalidCaller => {
            operation_refusal_response("permission-denied", id)
        }
        operation::Refusal::UnknownOperation => error_response(404, "operation-not-found"),
        _ => error_response(503, "execution-failed"),
    }
}

pub(crate) fn retry(ms: Option<u64>) -> HttpResponse {
    let mut response = crate::detailed_error_response(
        503,
        "retry",
        None,
        ms.map(|ms| json!({"retry_after_ms":ms})),
    );
    response.retry_after_ms = ms;
    response
}

fn operation_refusal_response(code: &str, operation: &str) -> HttpResponse {
    HttpResponse {
        retry_after_ms: None,
        read: None,
        status: 403,
        body: serde_json::to_vec(&json!({
            "error": { "code": code, "operation": operation }
        }))
        .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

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
