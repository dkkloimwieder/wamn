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
    SourceNotFound,
    InvalidRequest,
    InvalidPayload,
    ExecutionFailed,
    PermissionDenied(PermissionDenial),
}

/// Why a native route refused a request.
#[derive(Debug)]
pub enum Refusal<D = DeclaredRefusal> {
    /// A refusal before the operation can deliver an outcome.
    Delivery(DeliveryError),
    /// The refusal declared by the operation contract.
    Declared(Box<D>),
    /// A failure of the host or of a service it calls.
    Failed(anyhow::Error),
}

impl From<DeclaredRefusal> for Refusal {
    fn from(refusal: DeclaredRefusal) -> Self {
        Self::Declared(Box::new(refusal))
    }
}

impl<D> From<anyhow::Error> for Refusal<D> {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

impl Refusal<Value> {
    /// Build a declared refusal with its original code and detail.
    pub fn declared(code: &str, detail: Value) -> Self {
        let error = serde_json::Map::from_iter([
            ("code".to_owned(), Value::String(code.to_owned())),
            ("detail".to_owned(), detail),
        ]);
        Self::Declared(Box::new(Value::Object(error)))
    }
}

/// Parse the JSON input of an admitted native route.
pub fn parse<T: serde::de::DeserializeOwned, D>(payload: &Value) -> Result<T, Refusal<D>> {
    T::deserialize(payload).map_err(|_| Refusal::Delivery(DeliveryError::InvalidPayload))
}

/// Decode a request with the contract of its host operation.
pub fn parse_route<I: serde::de::DeserializeOwned, O: serde::Serialize, D>(
    route: &wamn_routes::HostRouteContract<I, O>,
    payload: &Value,
) -> Result<I, Refusal<D>> {
    route
        .parse(payload)
        .map_err(|_| Refusal::Delivery(DeliveryError::InvalidPayload))
}

/// Decode, handle and report one admitted native route request.
pub async fn serve<D: TryInto<Value>>(
    attachment: &HostAttachment,
    payload: Value,
    caller: AuthenticatedCaller,
    handle: impl AsyncFnOnce(
        &HostAttachment,
        AuthenticatedCaller,
        Option<&str>,
        Value,
    ) -> Result<Value, Refusal<D>>,
) -> Result<DeliveryOutcome, DeliveryError> {
    let (request_id, input) =
        host_wire::request_element(payload, attachment).ok_or(DeliveryError::InvalidPayload)?;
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
    result: Result<Value, Refusal<impl TryInto<Value>>>,
) -> Result<DeliveryOutcome, DeliveryError> {
    let result = match result {
        Ok(result) => Ok(result),
        Err(Refusal::Declared(error)) => Err((*error)
            .try_into()
            .map_err(|_| DeliveryError::ExecutionFailed)?),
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
        Err(DeliveryError::InvalidPayload) if file => (400, refusal_body("invalid-input")),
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
