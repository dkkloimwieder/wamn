//! Native host-route requests and operation authorization.
use crate::MAX_HOST_CALL_DURATION;
use crate::ingress::AuthenticatedCaller;
use std::fmt;
use wamn_routes::{HostAttachment, HostRouteSet};

pub const OPERATION_METRICS_ID: &str = "wamn-operation";
pub const PERMISSION_DENIED: &str = "permission-denied";
pub const EXECUTION_FAILED: &str = "execution-failed";

/// The JSON response of a native platform endpoint.
pub type DeliveryOutcome = String;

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

/// Admit one native platform endpoint under its authenticated attachment.
pub fn resolve_authorized_host_route(
    routes: HostRouteSet,
    id: &wamn_package::canonical_name::CanonicalName,
    caller: Option<&AuthenticatedCaller>,
) -> Option<Result<&'static HostAttachment, DeliveryError>> {
    let (_, attachment) = routes.attachments().find(|(name, _)| *name == id)?;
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

/// How the router driver answered one delivery. The variants are the arms of
/// the driver match in the host's delivery. The host classifies nothing else.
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

/// The host call ceiling in milliseconds. The constant is well under an hour,
/// so it fits every width this bound converts to.
fn max_host_call_ms() -> u64 {
    u64::try_from(MAX_HOST_CALL_DURATION.as_millis()).unwrap_or(u64::MAX)
}

/// A node deadline bounded to the host call ceiling.
pub fn bounded_node_deadline_ms(deadline_ms: Option<u64>) -> u64 {
    deadline_ms
        .unwrap_or(max_host_call_ms())
        .clamp(1, max_host_call_ms())
}
