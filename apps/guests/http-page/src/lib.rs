//! Paginated HTTP palette component.

#![cfg_attr(
    target_arch = "wasm32",
    expect(unsafe_code, reason = "wit-bindgen generated FFI glue")
)]

use std::time::{Duration, Instant};

use bindings::exports::wamn::node::async_handler::{Emission, Guest, NodeContext, NodeError};
use bindings::wamn::connection::http::{Header, Request, Response};
use bindings::wamn::node::types::{ErrorDetail, RateLimitDetail};
use http_common::{classify_connection_error, configured_headers, push_header_unless_present};
use node_errors::{invalid_config, parse_config, parse_input, terminal};

#[expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen 0.61 emits Vec::from_raw_parts with equal length and capacity"
)]
mod bindings {
    wit_bindgen::generate!({
        world: "wamn:http-page/http-page@0.1.0",
        path: [
            "../../../wit/wamn-connection",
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

const MAX_PAGES: usize = 1_000;

struct Component;

impl Guest for Component {
    async fn run(context: NodeContext, input: String) -> Result<Emission, NodeError> {
        let deadline = context
            .deadline_ms
            .and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms)));
        let input = parse_input(&input, |error| format!("input is not JSON: {error}"))?;
        let config = parse_config(&context.config, |error| {
            format!("config is not JSON: {error}")
        })?;
        let carry = carried_input(&config, &input)?;
        let mut headers = configured_headers(&config)?;
        if let Some(traceparent) = context.traceparent {
            push_header_unless_present(&mut headers, "traceparent", traceparent.into_bytes());
        }
        if let Some(tracestate) = context.tracestate {
            push_header_unless_present(&mut headers, "tracestate", tracestate.into_bytes());
        }
        let pages = collect_pages(&config, &input, headers, deadline, async |request| {
            bindings::wamn::connection::http::send(request)
                .await
                .map_err(classify_connection_error)
        })
        .await?;
        Ok(Emission {
            payload: page_output(pages, carry).to_string(),
            port: None,
        })
    }
}

fn carried_input(
    config: &serde_json::Value,
    input: &serde_json::Value,
) -> Result<Option<serde_json::Value>, NodeError> {
    let Some(pointer) = config.get("carry-input-pointer") else {
        return Ok(None);
    };
    let pointer = pointer
        .as_str()
        .ok_or_else(|| invalid_config("carry-input-pointer must be a JSON pointer string"))?;
    input.pointer(pointer).cloned().map(Some).ok_or_else(|| {
        terminal(
            "invalid-input-pointer",
            "carry-input-pointer has no target in the input",
        )
    })
}

#[derive(Debug)]
struct Pages {
    items: Vec<serde_json::Value>,
    external_system_id: Option<String>,
}

fn page_output(pages: Pages, carry: Option<serde_json::Value>) -> serde_json::Value {
    let mut output = serde_json::json!({
        "external_system_id": pages.external_system_id,
    });
    output["items"] = serde_json::Value::Array(pages.items);
    if let Some(carry) = carry {
        output["carry"] = carry;
    }
    output
}

fn required_string(config: &serde_json::Value, field: &str) -> Result<String, NodeError> {
    config
        .get(field)
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| invalid_config(format!("{field} must be a string")))
}

fn response_error(response: &Response) -> ErrorDetail {
    ErrorDetail {
        message: format!("upstream answered HTTP {}", response.status),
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

#[cfg(target_arch = "wasm32")]
bindings::export!(Component with_types_in bindings);

/// Collect pages without retaining any transport or run state between calls.
async fn collect_pages<F, Fut>(
    config: &serde_json::Value,
    input: &serde_json::Value,
    mut headers: Vec<Header>,
    deadline: Option<Instant>,
    mut send: F,
) -> Result<Pages, NodeError>
where
    F: FnMut(Request) -> Fut,
    Fut: core::future::Future<Output = Result<Response, NodeError>>,
{
    let requirement = required_string(config, "requirement")?;
    let method = if config.get("method").is_some() {
        required_string(config, "method")?.to_ascii_uppercase()
    } else {
        "GET".into()
    };
    let request_body = if config.get("body-input-pointer").is_some() {
        let pointer = required_string(config, "body-input-pointer")?;
        let value = input.pointer(&pointer).ok_or_else(|| {
            terminal(
                "invalid-input-pointer",
                "body-input-pointer has no target in the input",
            )
        })?;
        headers.retain(|header| !header.name.eq_ignore_ascii_case("content-type"));
        headers.push(Header {
            name: "content-type".into(),
            value: b"application/json".to_vec(),
        });
        Some(value.to_string().into_bytes())
    } else {
        None
    };
    let mut path = required_string(config, "path-and-query")?;
    if !path.starts_with('/') || path.starts_with("//") {
        return Err(invalid_config(
            "path-and-query must be a relative absolute-path",
        ));
    }
    let items_pointer = required_string(config, "items")?;
    let page = &config["page"];
    let style = required_string(page, "style")?;
    let mut offset = 0_u64;
    let mut limit = 0_usize;
    let mut offset_param = String::new();
    let mut has_more_pointer = None;
    match style.as_str() {
        "offset" => {
            let limit_param = required_string(page, "limit")?;
            offset_param = required_string(page, "offset")?;
            limit = query_value(&path, &limit_param)
                .and_then(|value| value.parse().ok())
                .filter(|limit| *limit > 0)
                .ok_or_else(|| invalid_config("path-and-query must carry a positive limit"))?;
            if let Some(value) = query_value(&path, &offset_param) {
                offset = value
                    .parse()
                    .map_err(|_| invalid_config("offset must be an unsigned integer"))?;
            } else if method == "POST" {
                path = set_query(&path, &offset_param, "0");
            }
            if page.get("has-more").is_some() {
                has_more_pointer = Some(required_string(page, "has-more")?);
            }
        }
        "cursor" => {
            required_string(page, "pointer")?;
            required_string(page, "param")?;
        }
        "link-header" => {}
        _ => return Err(invalid_config("unknown page style")),
    }
    let mut collected = Vec::new();
    let mut external_system_id = None;
    let deadline_elapsed = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
    for page_number in 0..MAX_PAGES {
        if deadline_elapsed() {
            return Err(NodeError::Cancelled);
        }
        let response = send(Request {
            requirement: requirement.clone(),
            method: method.clone(),
            path_and_query: path.clone(),
            headers: headers.clone(),
            body: request_body.clone(),
            idempotency_key: None,
        })
        .await;
        if deadline_elapsed() {
            return Err(NodeError::Cancelled);
        }
        let response = response?;
        match response.status {
            429 => {
                return Err(NodeError::RateLimited(RateLimitDetail {
                    detail: response_error(&response),
                    retry_after_ms: retry_after_ms(&response.headers),
                }));
            }
            408 | 500..=599 => return Err(NodeError::Retryable(response_error(&response))),
            400..=499 => return Err(NodeError::Terminal(response_error(&response))),
            _ => {}
        }
        if page_number == 0 {
            external_system_id = response.external_system;
        } else if external_system_id != response.external_system {
            return Err(terminal(
                "invalid-page",
                "external system changed between pages",
            ));
        }
        let mut body: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|error| terminal("invalid-page", format!("page is not JSON: {error}")))?;
        let count = body
            .pointer(&items_pointer)
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| terminal("invalid-page", "items pointer must select an array"))?
            .len();
        let next_path = match style.as_str() {
            "offset" => {
                let has_more = match &has_more_pointer {
                    Some(pointer) => body
                        .pointer(pointer)
                        .and_then(serde_json::Value::as_bool)
                        .ok_or_else(|| {
                            terminal("invalid-page", "has-more pointer must select a boolean")
                        })?,
                    None => count >= limit,
                };
                if has_more {
                    offset = offset
                        .checked_add(limit as u64)
                        .ok_or_else(|| terminal("invalid-page", "offset overflow"))?;
                    Some(set_query(&path, &offset_param, &offset.to_string()))
                } else {
                    None
                }
            }
            "cursor" => {
                let pointer = required_string(page, "pointer")?;
                match body.pointer(&pointer) {
                    None | Some(serde_json::Value::Null) => None,
                    Some(value) => {
                        let cursor = value.as_str().ok_or_else(|| {
                            terminal("invalid-page", "next cursor must be a string")
                        })?;
                        let param = required_string(page, "param")?;
                        (!cursor.is_empty()).then(|| set_query(&path, &param, cursor))
                    }
                }
            }
            "link-header" => next_link(&response.headers)?,
            _ => unreachable!(),
        };
        let Some(serde_json::Value::Array(items)) = body
            .pointer_mut(&items_pointer)
            .map(serde_json::Value::take)
        else {
            unreachable!("the items pointer still selects the validated array");
        };
        collected.extend(items);
        let Some(next_path) = next_path else {
            if deadline_elapsed() {
                return Err(NodeError::Cancelled);
            }
            return Ok(Pages {
                items: collected,
                external_system_id,
            });
        };
        if next_path == path {
            return Err(terminal(
                "invalid-page",
                "next page repeats the current path",
            ));
        }
        path = next_path;
    }
    Err(terminal("invalid-page", "page limit exceeded"))
}

fn query_value<'a>(path: &'a str, name: &str) -> Option<&'a str> {
    path.split_once('?')?
        .1
        .split('&')
        .filter_map(|part| part.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn encode_query(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            use core::fmt::Write as _;
            write!(encoded, "%{byte:02X}").expect("write to a string");
        }
    }
    encoded
}

fn set_query(path: &str, name: &str, value: &str) -> String {
    let (base, query) = path.split_once('?').unwrap_or((path, ""));
    let name = encode_query(name);
    let mut parts: Vec<_> = query
        .split('&')
        .filter(|part| !part.is_empty())
        .filter(|part| part.split('=').next() != Some(name.as_str()))
        .map(String::from)
        .collect();
    parts.push(format!("{name}={}", encode_query(value)));
    format!("{base}?{}", parts.join("&"))
}

fn next_link(headers: &[Header]) -> Result<Option<String>, NodeError> {
    for header in headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case("link"))
    {
        let value = core::str::from_utf8(&header.value)
            .map_err(|_| terminal("invalid-page", "Link header is not UTF-8"))?;
        for link in value.split(',') {
            let mut parts = link.trim().split(';');
            let target = parts.next().unwrap_or_default().trim();
            let is_next =
                parts
                    .filter_map(|part| part.trim().split_once('='))
                    .any(|(key, value)| {
                        key == "rel"
                            && value
                                .trim_matches('"')
                                .split_whitespace()
                                .any(|rel| rel == "next")
                    });
            if !is_next {
                continue;
            }
            let target = target
                .strip_prefix('<')
                .and_then(|target| target.strip_suffix('>'))
                .ok_or_else(|| {
                    terminal(
                        "invalid-page",
                        "next link must be enclosed in angle brackets",
                    )
                })?;
            if target.contains("://") || target.starts_with("//") {
                return Err(terminal(
                    "invalid-page",
                    "absolute next URLs are not followed",
                ));
            }
            return Ok(Some(target.to_string()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
