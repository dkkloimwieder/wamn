use crate::bindings::wamn::connection::http::{ConnectionError, Header};
use crate::bindings::wamn::node::types::{ErrorDetail, NodeError};
use crate::node_errors::{invalid_config, terminal};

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

fn retryable(code: &str, message: impl Into<String>) -> NodeError {
    NodeError::Retryable(ErrorDetail {
        message: message.into(),
        code: Some(code.to_string()),
    })
}
