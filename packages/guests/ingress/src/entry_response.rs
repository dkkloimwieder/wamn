//! Request element response bodies shared by the guest and its native tests.

pub(crate) use wamn_routes::route_http::retry;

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
