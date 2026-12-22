use crate::bindings::wamn::connection::http::{ConnectionError, Header, Response};
use crate::bindings::wamn::node::types::{ErrorDetail, NodeError, RateLimitDetail};
use crate::node_errors::{invalid_config, terminal};

pub(super) fn required_string(
    config: &serde_json::Value,
    field: &str,
) -> Result<String, NodeError> {
    config
        .get(field)
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| invalid_config(format!("{field} must be a string")))
}

pub(super) fn configured_headers(config: &serde_json::Value) -> Result<Vec<Header>, NodeError> {
    let Some(headers) = config.get("headers") else {
        return Ok(Vec::new());
    };
    let headers = headers
        .as_object()
        .ok_or_else(|| invalid_config("headers must be an object of strings"))?;
    headers
        .iter()
        .map(|(name, value)| {
            let value = value
                .as_str()
                .ok_or_else(|| invalid_config(format!("header {name:?} must be a string")))?;
            Ok(Header {
                name: name.to_ascii_lowercase(),
                value: value.as_bytes().to_vec(),
            })
        })
        .collect()
}

pub(super) fn push_header_unless_present(headers: &mut Vec<Header>, name: &str, value: Vec<u8>) {
    if !headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case(name))
    {
        headers.push(Header {
            name: name.to_string(),
            value,
        });
    }
}

pub(super) fn classify_connection_error(error: ConnectionError) -> NodeError {
    match error {
        ConnectionError::CredentialUnavailable | ConnectionError::Timeout => retryable(
            "connection-unavailable",
            format!("connection failed: {error:?}"),
        ),
        ConnectionError::Transport(detail) => retryable("http-transport", detail),
        ConnectionError::Unbound
        | ConnectionError::Incompatible
        | ConnectionError::AuthorityDenied
        | ConnectionError::AttestationInvalid
        | ConnectionError::Unauthorized => terminal(
            "connection-denied",
            format!("connection refused: {error:?}"),
        ),
    }
}

pub(super) fn classify_status(response: &Response) -> Result<(), NodeError> {
    match response.status {
        429 => Err(NodeError::RateLimited(RateLimitDetail {
            detail: response_error(response),
            retry_after_ms: retry_after_ms(&response.headers),
        })),
        408 | 500..=599 => Err(NodeError::Retryable(response_error(response))),
        400..=499 => Err(NodeError::Terminal(response_error(response))),
        _ => Ok(()),
    }
}

fn response_error(response: &Response) -> ErrorDetail {
    ErrorDetail {
        message: format!("the server answered HTTP {}", response.status),
        code: Some(format!("HTTP_{}", response.status)),
    }
}

fn retry_after_ms(headers: &[Header]) -> Option<u64> {
    headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case("retry-after"))
        .and_then(|header| core::str::from_utf8(&header.value).ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .and_then(|seconds| seconds.checked_mul(1_000))
}

fn retryable(code: &str, message: impl Into<String>) -> NodeError {
    NodeError::Retryable(ErrorDetail {
        message: message.into(),
        code: Some(code.to_string()),
    })
}
