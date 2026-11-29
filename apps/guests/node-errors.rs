use serde_json::Value;

use crate::bindings::wamn::node::types::{ErrorDetail, NodeError};

pub(super) fn parse_input(
    input: &str,
    message: impl FnOnce(serde_json::Error) -> String,
) -> Result<Value, NodeError> {
    serde_json::from_str(input).map_err(|error| invalid_input("invalid_input", message(error)))
}

pub(super) fn parse_config(
    config: &str,
    message: impl FnOnce(serde_json::Error) -> String,
) -> Result<Value, NodeError> {
    serde_json::from_str(config).map_err(|error| invalid_config(message(error)))
}

pub(super) fn invalid_input(code: &str, message: impl Into<String>) -> NodeError {
    NodeError::InvalidInput(ErrorDetail {
        message: message.into(),
        code: Some(code.to_owned()),
    })
}

pub(super) fn invalid_config(message: impl Into<String>) -> NodeError {
    terminal("invalid_config", message)
}

pub(super) fn terminal(code: &str, message: impl Into<String>) -> NodeError {
    NodeError::Terminal(ErrorDetail {
        message: message.into(),
        code: Some(code.to_owned()),
    })
}
