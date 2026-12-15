//! Ordinary HTTP request palette component.

#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]

use std::collections::BTreeMap;

use bindings::exports::wamn::node::async_handler::{Emission, Guest, NodeContext, NodeError};
use bindings::wamn::connection::http::{Request, Response};
use http_common::{
    classify_connection_error, classify_status, configured_headers, push_header_unless_present,
    required_string,
};
use node_errors::{invalid_config, parse_config, parse_input, terminal};

#[allow(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]
mod bindings {
    wit_bindgen::generate!({
        world: "wamn:http-request/http-request@0.1.0",
        path: [
            "../../../wit/wamn-connection",
            "../../../wit/wamn-log",
            "../../../wit/wamn-node",
            "wit",
        ],
        generate_all,
        async: [
            "import:wamn:connection/http@0.1.0#send",
            "export:wamn:node/async-handler@0.2.0#run",
        ],
    });
}

#[path = "../../http-common.rs"]
mod http_common;
#[path = "../../node-errors.rs"]
mod node_errors;

struct Component;

impl Guest for Component {
    async fn run(context: NodeContext, input: String) -> Result<Emission, NodeError> {
        let value = parse_input(&input, |error| format!("input is not JSON: {error}"))?;
        let config = parse_config(&context.config, |error| {
            format!("config is not JSON: {error}")
        })?;
        let requirement = required_string(&config, "requirement")?;
        let method = required_string(&config, "method")?.to_ascii_uppercase();
        let path_and_query = request_path(&config, &value)?;
        let body = request_body(&config, &value, &input)?;

        let mut headers = configured_headers(&config)?;
        if let Some(traceparent) = context.traceparent {
            push_header_unless_present(&mut headers, "traceparent", traceparent.into_bytes());
        }
        if let Some(tracestate) = context.tracestate {
            push_header_unless_present(&mut headers, "tracestate", tracestate.into_bytes());
        }

        let request = Request {
            requirement,
            method,
            path_and_query,
            headers,
            body: Some(body),
            idempotency_key: Some(format!(
                "{}:{}:{}",
                context.delivery_id, context.node_id, context.occurrence
            )),
        };
        match bindings::wamn::connection::http::send(request).await {
            Ok(response) => classify_response(response),
            Err(error) => Err(classify_connection_error(error)),
        }
    }
}

fn selected_input<'a>(
    config: &serde_json::Value,
    input: &'a serde_json::Value,
    field: &str,
) -> Result<Option<&'a serde_json::Value>, NodeError> {
    if config.get(field).is_none() {
        return Ok(None);
    }
    let pointer = required_string(config, field)?;
    input.pointer(&pointer).map(Some).ok_or_else(|| {
        terminal(
            "invalid-input-pointer",
            format!("{field} has no target in the input"),
        )
    })
}

fn request_path(
    config: &serde_json::Value,
    input: &serde_json::Value,
) -> Result<String, NodeError> {
    let path = match selected_input(config, input, "path-input-pointer")? {
        Some(value) => value.as_str().map(String::from).ok_or_else(|| {
            terminal(
                "invalid-input-pointer",
                "path-input-pointer must select a string",
            )
        })?,
        None => required_string(config, "path-and-query")?,
    };
    if !path.starts_with('/') || path.starts_with("//") {
        return Err(invalid_config(
            "path-and-query must be a relative absolute-path",
        ));
    }
    Ok(path)
}

fn request_body(
    config: &serde_json::Value,
    input: &serde_json::Value,
    original: &str,
) -> Result<Vec<u8>, NodeError> {
    Ok(match selected_input(config, input, "body-input-pointer")? {
        Some(value) => value.to_string().into_bytes(),
        None => original.as_bytes().to_vec(),
    })
}

fn classify_response(response: Response) -> Result<Emission, NodeError> {
    classify_status(&response)?;
    let headers: BTreeMap<_, _> = response
        .headers
        .into_iter()
        .map(|header| {
            (
                header.name.to_ascii_lowercase(),
                String::from_utf8_lossy(&header.value).into_owned(),
            )
        })
        .collect();
    let body = serde_json::from_slice::<serde_json::Value>(&response.body).unwrap_or_else(|_| {
        serde_json::Value::String(String::from_utf8_lossy(&response.body).into_owned())
    });
    let payload = serde_json::json!({
        "status": response.status,
        "headers": headers,
        "body": body,
    });
    Ok(Emission {
        payload: payload.to_string(),
        port: None,
    })
}

#[cfg(target_arch = "wasm32")]
bindings::export!(Component with_types_in bindings);

#[cfg(test)]
mod tests;
