//! Native host-route requests and operation authorization.
use crate::MAX_HOST_CALL_MS;
use crate::ingress::AuthenticatedCaller;
use serde_json::{Value, json};
use std::fmt;
use wamn_routes::host_wire::{self, DeclaredRefusal};
use wamn_routes::{HostAttachment, HostRouteSet};

pub const PERMISSION_DENIED: &str = "permission-denied";
pub const EXECUTION_FAILED: &str = "execution-failed";
/// The native file service could not complete the request.
pub const FILE_UNAVAILABLE: &str = "file_unavailable";

/// The JSON response of a native platform endpoint.
pub type DeliveryOutcome = Value;

#[derive(Debug, Clone)]
pub struct PermissionDenial {
    pub operation: String,
}

#[derive(Debug, Clone)]
pub enum DeliveryError {
    Retry { after_ms: u64 },
    SourceNotFound,
    InvalidRequest,
    InvalidPayload(String),
    ExecutionFailed,
    PermissionDenied(PermissionDenial),
}

/// Why a native route refused a request.
#[derive(Debug)]
pub enum Refusal {
    /// A refusal before the operation can deliver an outcome.
    Delivery(DeliveryError),
    /// The refusal declared by the operation contract.
    Declared(Box<DeclaredRefusal>),
    /// A failure of the host or of a service it calls.
    Failed(anyhow::Error),
}

impl From<DeclaredRefusal> for Refusal {
    fn from(refusal: DeclaredRefusal) -> Self {
        Self::Declared(Box::new(refusal))
    }
}

impl From<anyhow::Error> for Refusal {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

/// Parse the JSON input of an admitted native route.
pub fn parse<T: serde::de::DeserializeOwned>(payload: &Value) -> Result<T, Refusal> {
    serde_path_to_error::deserialize(payload).map_err(|error| invalid_payload(error.path()))
}

fn invalid_payload(path: &serde_path_to_error::Path) -> Refusal {
    use serde_path_to_error::Segment;
    let mut pointer = String::new();
    for segment in path {
        let token = match segment {
            Segment::Map { key } | Segment::Enum { variant: key } => host_wire::pointer_token(key),
            Segment::Seq { index } => index.to_string(),
            Segment::Unknown => break,
        };
        pointer.push('/');
        pointer.push_str(&token);
    }
    Refusal::Delivery(DeliveryError::InvalidPayload(pointer))
}

/// Decode a request with the contract of its host operation.
pub fn parse_route<'de, I: serde::de::DeserializeOwned, O: serde::Serialize>(
    route: &wamn_routes::HostRouteContract<I, O>,
    payload: impl serde::Deserializer<'de>,
) -> Result<I, Refusal> {
    let mut track = serde_path_to_error::Track::new();
    route
        .parse(serde_path_to_error::Deserializer::new(payload, &mut track))
        .map_err(|_| invalid_payload(&track.path()))
}

/// Decode, handle and report one admitted native route request.
pub async fn serve(
    attachment: &HostAttachment,
    payload: Value,
    caller: AuthenticatedCaller,
    handle: impl AsyncFnOnce(
        &HostAttachment,
        AuthenticatedCaller,
        Option<&str>,
        Value,
    ) -> Result<Value, Refusal>,
) -> Result<DeliveryOutcome, DeliveryError> {
    let (request_id, input) =
        host_wire::request_element(payload, attachment).map_err(DeliveryError::InvalidPayload)?;
    let result = handle(
        attachment,
        caller,
        request_id.as_ref().and_then(Value::as_str),
        input,
    )
    .await;
    delivery_outcome(attachment, request_id, result)
}

/// Report the outcome of an admitted native route.
fn delivery_outcome(
    attachment: &HostAttachment,
    request_id: Option<Value>,
    result: Result<Value, Refusal>,
) -> Result<DeliveryOutcome, DeliveryError> {
    let result = match result {
        Ok(result) => Ok(result),
        Err(Refusal::Declared(error)) => {
            Err(serde_json::to_value(error).map_err(|_| DeliveryError::ExecutionFailed)?)
        }
        Err(Refusal::Delivery(DeliveryError::InvalidPayload(mut pointer))) => {
            let prefix = if request_id.is_some() {
                "/0/value"
            } else {
                "/0"
            };
            pointer.insert_str(0, prefix);
            return Err(DeliveryError::InvalidPayload(pointer));
        }
        Err(Refusal::Delivery(error)) => return Err(error),
        Err(Refusal::Failed(error)) => {
            tracing::warn!(%error, reference = attachment.reference, "host route failed");
            return Err(DeliveryError::ExecutionFailed);
        }
    };
    Ok(host_wire::outcome_element(request_id, result))
}

/// Build the HTTP body of a refusal before delivery.
pub fn refusal_body(code: &str) -> Value {
    json!({"error": {"code": code}})
}

/// Convert native delivery results into HTTP status and body.
pub fn http_result(
    attachment: &HostAttachment,
    outcome: Result<DeliveryOutcome, DeliveryError>,
) -> (u16, Value) {
    let file = attachment.route.operation.is_file_json();
    match outcome {
        Ok(body) => (200, body),
        Err(DeliveryError::InvalidPayload(pointer)) => (
            400,
            json!({"error":{"code":"schema-invalid","data":{"pointer":pointer}}}),
        ),
        Err(DeliveryError::ExecutionFailed) if file => (503, refusal_body(FILE_UNAVAILABLE)),
        Err(DeliveryError::PermissionDenied(denial)) => (
            403,
            json!({
                "error": {"code": PERMISSION_DENIED, "operation": denial.operation}
            }),
        ),
        _ => (503, refusal_body(EXECUTION_FAILED)),
    }
}

/// Admit one JSON platform endpoint under its authenticated attachment.
pub fn resolve_authorized_host_route(
    routes: HostRouteSet,
    id: &wamn_package::canonical_name::CanonicalName,
    caller: Option<&AuthenticatedCaller>,
) -> Option<Result<&'static HostAttachment, DeliveryError>> {
    let attachment = routes
        .attachment(id)
        .filter(|attachment| !attachment.route.is_native_only())?;
    if caller.is_none_or(|caller| caller.attachment_id() != id) {
        return Some(Err(DeliveryError::InvalidRequest));
    }
    Some(
        authorize_registered_operation(caller, attachment.registered_operation())
            .map(|()| attachment)
            .map_err(|denial| lower_operation_refusal(&denial)),
    )
}

/// The wire refusal for an operation the caller may not invoke.
pub fn lower_operation_refusal(denial: &OperationRefusal) -> DeliveryError {
    DeliveryError::PermissionDenied(PermissionDenial {
        operation: denial.operation().to_owned(),
    })
}

/// How the router driver answered one delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryClass {
    Delivered,
    PermissionDenied,
    ExecutionFailed,
}

impl DeliveryClass {
    /// The `wamn.delivery.error` value, or `None` for the one delivered class.
    pub fn error(self) -> Option<&'static str> {
        match self {
            DeliveryClass::Delivered => None,
            DeliveryClass::PermissionDenied => Some(PERMISSION_DENIED),
            DeliveryClass::ExecutionFailed => Some(EXECUTION_FAILED),
        }
    }
}

/// Exact operation authority missing from the originating caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationRefusal {
    operation: Box<str>,
}

impl OperationRefusal {
    pub fn operation(&self) -> &str {
        &self.operation
    }
}

impl fmt::Display for OperationRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "permission denied for operation {}",
            self.operation
        )
    }
}

impl std::error::Error for OperationRefusal {}

/// Make sure that the originating caller holds the registered operation grant.
pub fn authorize_registered_operation(
    caller: Option<&AuthenticatedCaller>,
    operation: Option<&wamn_package::registered_operation::RegisteredOperation>,
) -> Result<(), OperationRefusal> {
    let Some(operation) = operation else {
        return Ok(());
    };
    caller
        .filter(|caller| caller.permits(operation.as_str()))
        .map(|_| ())
        .ok_or_else(|| OperationRefusal {
            operation: operation.as_str().into(),
        })
}

/// A node deadline bounded to the host call ceiling.
pub fn bounded_node_deadline_ms(deadline_ms: Option<u64>) -> u64 {
    deadline_ms
        .unwrap_or(MAX_HOST_CALL_MS)
        .clamp(1, MAX_HOST_CALL_MS)
}

#[test]
fn schema_errors_point_into_the_request() {
    use wamn_routes::{HostOperation, host_operations as routes};

    let (_, attachment) = HostRouteSet::App
        .attachments()
        .find(|(_, route)| route.route.operation == HostOperation::AppUserLookup)
        .unwrap();
    let error = parse_route(&routes::APP_USER_LOOKUP, &json!({"x~/":1})).unwrap_err();
    let outcome = delivery_outcome(attachment, None, Err(error));
    let (status, body) = http_result(attachment, outcome);
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "schema-invalid");
    assert_eq!(body["error"]["data"]["pointer"], "/0/x~0~1");
}
