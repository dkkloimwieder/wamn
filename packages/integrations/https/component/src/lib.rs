//! Send HTTPS requests through the server connection.
#![expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits equal length and capacity"
)]
#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]
wit_bindgen::generate!({
    world: "https:component/https@0.1.0",
    path: [
        "../../../../wit/wamn-connection",
        "../../../../wit/wamn-node",
        "../../../target/wamn/https/wit",
        "wit/authored.wit",
    ],
    generate_all,
    async: true,
});

use contract::{HttpErrorDetail, SendError, SendRequest, SendResult};
use exports::https::request::send as contract;
use http::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use serde_json::Value;
use wamn::connection::http::{ConnectionError, Header, Request, Response, send};
use wamn::node::types::{ErrorDetail, JsonValue, NodeContext, NodeError};

struct Component;
#[cfg(target_arch = "wasm32")]
export!(Component);

mod operation {
    use super::contract;
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../target/wamn/https/wit/request_send_operation.rs"
    ));
}

impl contract::Guest for Component {
    async fn run(
        context: NodeContext,
        input: operation::Input,
    ) -> Result<operation::Output, NodeError> {
        operation::validate(&input).map_err(|error| {
            NodeError::InvalidInput(ErrorDetail {
                message: error.context().to_owned(),
                code: Some("invalid_input".into()),
            })
        })?;
        Ok(operation::run(input, &mut (), async |(), input| {
            let mut request = prepare(input)?;
            for (name, value) in [
                ("traceparent", &context.traceparent),
                ("tracestate", &context.tracestate),
            ] {
                if let Some(value) = value {
                    request.headers.push(Header {
                        name: name.into(),
                        value: value.as_bytes().to_vec(),
                    });
                }
            }
            response_parts(
                send(request)
                    .await
                    .map_err(|error| connection_error(&error))?,
            )
        })
        .await)
    }
}

fn invalid(field: &str) -> SendError {
    operation::map_error("invalid_input", |key| {
        (key == "field").then(|| format!("value.{field}"))
    })
}

fn prepare(input: SendRequest) -> Result<Request, SendError> {
    if !matches!(
        input.method.as_str(),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
    ) {
        return Err(invalid("method"));
    }
    if !input.path.starts_with('/') || input.path == "/" || input.path.starts_with("//") {
        return Err(invalid("path"));
    }
    let json = input.body.encoded_json;
    let body = match serde_json::from_str(&json) {
        Ok(Value::Null) => None,
        _ => Some(json.into_bytes()),
    };
    let mut headers = Vec::with_capacity(input.headers.len());
    let mut idempotency_key = None;
    let mut has_type = false;
    for header in input.headers {
        let name =
            HeaderName::from_bytes(header.name.as_bytes()).map_err(|_| invalid("headers"))?;
        if name == "idempotency-key" {
            if idempotency_key.is_some()
                || header.value.is_empty()
                || HeaderValue::from_str(&header.value).is_err()
            {
                return Err(invalid("headers"));
            }
            idempotency_key = Some(header.value);
            continue;
        }
        if name == CONTENT_TYPE {
            if body.is_none() {
                continue;
            }
            has_type = true;
        }
        headers.push(Header {
            name: header.name,
            value: header.value.into_bytes(),
        });
    }
    if body.is_some() && !has_type {
        headers.push(Header {
            name: CONTENT_TYPE.to_string(),
            value: b"application/json".to_vec(),
        });
    }
    Ok(Request {
        requirement: "server".into(),
        method: input.method,
        path_and_query: input.path,
        headers,
        body,
        idempotency_key,
    })
}

fn connection_error(error: &ConnectionError) -> SendError {
    match error {
        ConnectionError::CredentialUnavailable | ConnectionError::Transport(_) => SendError::Retry,
        ConnectionError::Timeout => SendError::Timeout,
        _ => SendError::InternalError,
    }
}

fn response_parts(response: Response) -> Result<SendResult, SendError> {
    if !(200..300).contains(&response.status) {
        return Err(SendError::HttpError(HttpErrorDetail {
            observed: response.status.to_string(),
            body: match response.body.len() {
                1..=65_536 => String::from_utf8(response.body).ok(),
                _ => None,
            },
        }));
    }
    let headers = response
        .headers
        .into_iter()
        .map(|header| {
            (
                header.name.to_ascii_lowercase(),
                Value::String(String::from_utf8_lossy(&header.value).into_owned()),
            )
        })
        .collect();
    let body = if response.body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&response.body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&response.body).into_owned()))
    };
    Ok(SendResult {
        status: i32::from(response.status),
        headers: JsonValue {
            encoded_json: Value::Object(headers).to_string(),
        },
        body: JsonValue {
            encoded_json: body.to_string(),
        },
    })
}

#[cfg(test)]
mod tests;
