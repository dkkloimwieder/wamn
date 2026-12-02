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

fn operation_refusal_response(code: &str, operation: &str) -> HttpResponse {
    HttpResponse {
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
