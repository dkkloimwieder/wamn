use chrono::{DateTime, Utc};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Value, json};

use super::exports::netsuite::{record, restlet, suiteql, sync};
use super::wamn::connection::http::{self, ConnectionError, Header, Request, Response};
use super::wamn::node::types::{JsonValue, NodeContext, NodeError};

const RECORD_PATH: &str = "/services/rest/record/v1";
const QUERY_PATH: &str = "/services/rest/query/v1/suiteql";
const DEFAULT_RECORD_TYPE: &str = "customer";
const PAGE_SIZE: usize = 1_000;
const MAX_PAGES: usize = 1_000;
// Leave room for decoded JSON, its serialized result, and component memory.
const MAX_QUERY_BYTES: usize = 2 * 1024 * 1024;
const ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

#[derive(Debug)]
struct RequestError {
    type_: ErrorType,
}

#[derive(Debug)]
enum ErrorType {
    Input(&'static str),
    Connection(ConnectionError),
    Status(u16),
    InvalidResponse,
}

fn invalid(field: &'static str) -> RequestError {
    RequestError {
        type_: ErrorType::Input(field),
    }
}

fn invalid_response() -> RequestError {
    RequestError {
        type_: ErrorType::InvalidResponse,
    }
}

// Each generated contract has its own request, result and error types.
macro_rules! export_request {
    ($module:ident, $interface:path, $error:ident, $handler:ident) => {
        mod $module {
            use super::{ConnectionError, ErrorType, NodeContext, NodeError};
            use $interface as contract;
            include!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../target/wamn/netsuite/wit/",
                stringify!($module),
                "_operation.rs"
            ));

            impl contract::Guest for super::super::Component {
                async fn run(context: NodeContext, input: Input) -> Result<Output, NodeError> {
                    validate(&input)
                        .map_err(|error| super::super::invalid_input(error.context()))?;
                    Ok(run(input, &mut (), async |(), request| {
                        super::$handler(&context, request).await.map_err(|error| {
                            match error.type_ {
                                ErrorType::Input(field) => map_error("invalid_input", |key| {
                                    (key == "field").then(|| format!("value.{field}"))
                                }),
                                ErrorType::Connection(
                                    ConnectionError::CredentialUnavailable
                                    | ConnectionError::Transport(_),
                                ) => contract::$error::Retry,
                                ErrorType::Connection(ConnectionError::Timeout) => {
                                    contract::$error::Timeout
                                }
                                ErrorType::Status(status) => {
                                    contract::$error::UpstreamError(contract::UpstreamErrorDetail {
                                        observed: status.to_string(),
                                    })
                                }
                                ErrorType::Connection(_) | ErrorType::InvalidResponse => {
                                    contract::$error::InternalError
                                }
                            }
                        })
                    })
                    .await)
                }
            }
        }
    };
}

export_request!(record_get, super::record::get, GetError, get);
export_request!(record_create, super::record::create, CreateError, create);
export_request!(record_update, super::record::update, UpdateError, update);
export_request!(restlet_call, super::restlet::call, CallError, call);
export_request!(suiteql_query, super::suiteql::query, QueryError, query);
export_request!(sync_pull, super::sync::pull, PullError, pull);
export_request!(sync_push, super::sync::push, PushError, push);

fn record_path(record_type: Option<&str>) -> Result<String, RequestError> {
    let record_type = segment(record_type.unwrap_or(DEFAULT_RECORD_TYPE), "record_type")?;
    Ok(format!("{RECORD_PATH}/{record_type}"))
}

fn nonempty(value: &str, field: &'static str) -> Result<(), RequestError> {
    if value.trim().is_empty() {
        return Err(invalid(field));
    }
    Ok(())
}

fn segment<'a>(
    value: &'a str,
    field: &'static str,
) -> Result<percent_encoding::PercentEncode<'a>, RequestError> {
    if matches!(value, "." | "..") {
        return Err(invalid(field));
    }
    path_value(value, field)
}

fn path_value<'a>(
    value: &'a str,
    field: &'static str,
) -> Result<percent_encoding::PercentEncode<'a>, RequestError> {
    nonempty(value, field)?;
    // The bound HTTP interface refuses encoded path separators and null bytes.
    if value.contains(['/', '\\', '\0']) {
        return Err(invalid(field));
    }
    Ok(utf8_percent_encode(value, ENCODE))
}

async fn send(
    context: &NodeContext,
    method: &str,
    path_and_query: String,
    body: Option<Vec<u8>>,
    prefer_transient: bool,
) -> Result<Response, RequestError> {
    let mut headers = Vec::new();
    if body.is_some() {
        headers.push(header("content-type", b"application/json".to_vec()));
    }
    if prefer_transient {
        headers.push(header("prefer", b"transient".to_vec()));
    }
    for (name, value) in [
        ("traceparent", &context.traceparent),
        ("tracestate", &context.tracestate),
    ] {
        if let Some(value) = value {
            headers.push(header(name, value.as_bytes().to_vec()));
        }
    }
    let response = http::send(Request {
        requirement: "upstream".into(),
        method: method.into(),
        path_and_query,
        headers,
        body,
        idempotency_key: None,
    })
    .await
    .map_err(|source| RequestError {
        type_: ErrorType::Connection(source),
    })?;
    if !(200..300).contains(&response.status) {
        return Err(RequestError {
            type_: ErrorType::Status(response.status),
        });
    }
    Ok(response)
}

fn header(name: &str, value: Vec<u8>) -> Header {
    Header {
        name: name.into(),
        value,
    }
}

fn encoded(value: &Value) -> JsonValue {
    JsonValue {
        encoded_json: value.to_string(),
    }
}

fn response_parts(response: Response) -> (i32, JsonValue, JsonValue) {
    let headers: serde_json::Map<_, _> = response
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
    (
        i32::from(response.status),
        encoded(&Value::Object(headers)),
        encoded(&body),
    )
}

async fn get(
    context: &NodeContext,
    request: record::get::GetRequest,
) -> Result<record::get::GetResult, RequestError> {
    let path = record_path(request.record_type.as_deref())?;
    let id = segment(&request.id, "id")?;
    let response = send(context, "GET", format!("{path}/{id}"), None, false).await?;
    let (status, headers, body) = response_parts(response);
    Ok(record::get::GetResult {
        status,
        headers,
        body,
    })
}

async fn create(
    context: &NodeContext,
    request: record::create::CreateRequest,
) -> Result<record::create::CreateResult, RequestError> {
    let path = record_path(request.record_type.as_deref())?;
    let (method, path) = if let Some(key) = request.external_id.as_deref() {
        let key = path_value(key, "external_id")?;
        ("PUT", format!("{path}/eid:{key}"))
    } else {
        ("POST", path)
    };
    let body = request.body.encoded_json.into_bytes();
    let response = send(context, method, path, Some(body), false).await?;
    let (status, headers, body) = response_parts(response);
    Ok(record::create::CreateResult {
        status,
        headers,
        body,
    })
}

async fn update(
    context: &NodeContext,
    request: record::update::UpdateRequest,
) -> Result<record::update::UpdateResult, RequestError> {
    let path = record_path(request.record_type.as_deref())?;
    let id = segment(&request.id, "id")?;
    let body = request.body.encoded_json.into_bytes();
    let response = send(context, "PATCH", format!("{path}/{id}"), Some(body), false).await?;
    let (status, headers, body) = response_parts(response);
    Ok(record::update::UpdateResult {
        status,
        headers,
        body,
    })
}

async fn call(
    context: &NodeContext,
    request: restlet::call::CallRequest,
) -> Result<restlet::call::CallResult, RequestError> {
    nonempty(&request.script, "script")?;
    nonempty(&request.deploy, "deploy")?;
    let script = utf8_percent_encode(&request.script, ENCODE);
    let deploy = utf8_percent_encode(&request.deploy, ENCODE);
    let path = format!("/app/site/hosting/restlet.nl?script={script}&deploy={deploy}");
    let body = request.body.encoded_json.into_bytes();
    let response = send(context, "POST", path, Some(body), false).await?;
    let (status, headers, body) = response_parts(response);
    Ok(restlet::call::CallResult {
        status,
        headers,
        body,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    items: Vec<T>,
    has_more: bool,
}

async fn pages<T: serde::de::DeserializeOwned>(
    context: &NodeContext,
    q: &str,
) -> Result<(Vec<T>, Option<String>), RequestError> {
    let body = json!({ "q": q }).to_string().into_bytes();
    let mut items = Vec::new();
    let mut external_system = None;
    let mut remaining_bytes = MAX_QUERY_BYTES;
    for page in 0..MAX_PAGES {
        let offset = page * PAGE_SIZE;
        let path = format!("{QUERY_PATH}?limit={PAGE_SIZE}&offset={offset}");
        let response = send(context, "POST", path, Some(body.clone()), true).await?;
        remaining_bytes = remaining_bytes
            .checked_sub(response.body.len())
            .ok_or_else(invalid_response)?;
        if page == 0 {
            external_system = response.external_system;
        } else if external_system != response.external_system {
            return Err(invalid_response());
        }
        let mut page: Page<T> =
            serde_json::from_slice(&response.body).map_err(|_| invalid_response())?;
        if page.has_more && page.items.is_empty() {
            return Err(invalid_response());
        }
        items.append(&mut page.items);
        if !page.has_more {
            return Ok((items, external_system));
        }
    }
    Err(invalid_response())
}

async fn query(
    context: &NodeContext,
    request: suiteql::query::QueryRequest,
) -> Result<suiteql::query::QueryResult, RequestError> {
    if !request.q.to_ascii_lowercase().contains("order by id") {
        return Err(invalid("q"));
    }
    let (items, external_system_id) = pages(context, &request.q).await?;
    Ok(suiteql::query::QueryResult {
        items: encoded(&Value::Array(items)),
        external_system_id,
    })
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RecordId {
    Text(String),
    Number(u64),
}

#[derive(Deserialize)]
struct Customer {
    id: RecordId,
    name: String,
}

fn timestamp(value: &str, field: &'static str) -> Result<DateTime<Utc>, RequestError> {
    DateTime::parse_from_rfc3339(value)
        .map(|value| value.to_utc())
        .map_err(|_| invalid(field))
}

async fn pull(
    context: &NodeContext,
    request: sync::pull::PullRequest,
) -> Result<sync::pull::PullResult, RequestError> {
    let due = timestamp(&request.due, "due")?;
    let lower = request
        .last_synced_at
        .as_deref()
        .map_or(Ok(DateTime::UNIX_EPOCH), |value| {
            timestamp(value, "last_synced_at")
        })?;
    if lower >= due {
        return Err(invalid("due"));
    }
    let format = "%Y-%m-%d %H:%M:%S";
    let lower_sql = lower.format(format);
    let due_sql = due.format(format);
    let query = format!(
        "SELECT id, entityid AS name FROM customer \
         WHERE lastmodifieddate >= TO_DATE('{lower_sql}', 'YYYY-MM-DD HH24:MI:SS') \
         AND lastmodifieddate < TO_DATE('{due_sql}', 'YYYY-MM-DD HH24:MI:SS') ORDER BY id"
    );
    let (items, external_system_id) = pages::<Customer>(context, &query).await?;
    let external_system_id = external_system_id.ok_or_else(invalid_response)?;
    let items = items
        .into_iter()
        .map(|customer| {
            let key = match customer.id {
                RecordId::Text(key) if !key.trim().is_empty() => key,
                RecordId::Text(_) => return Err(invalid_response()),
                RecordId::Number(key) => key.to_string(),
            };
            Ok(sync::pull::CustomerItem {
                key,
                name: customer.name,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(sync::pull::PullResult {
        due: request.due,
        external_system_id,
        items,
    })
}

async fn push(
    context: &NodeContext,
    request: sync::push::PushRequest,
) -> Result<sync::push::PushResult, RequestError> {
    let path = record_path(request.record_type.as_deref())?;
    let key = path_value(&request.key, "key")?;
    let path = format!("{path}/eid:{key}");
    let body = json!({ "entityId": request.name, "externalId": request.key })
        .to_string()
        .into_bytes();
    let response = send(context, "PUT", path, Some(body), false).await?;
    let (status, headers, body) = response_parts(response);
    Ok(sync::push::PushResult {
        status,
        headers,
        body,
    })
}
