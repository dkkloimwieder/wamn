//! Declared refusal bodies for native routes.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "code", content = "detail", rename_all = "snake_case")]
pub enum DeclaredRefusal {
    ActiveRoleRequired {
        field: Value,
    },
    AdminCovered {
        field: Value,
    },
    AdminFixed {
        field: Value,
    },
    AppOperationsUnavailable {
        field: Value,
        message: String,
    },
    AppWriteIncomplete {
        env: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed: Option<Value>,
    },
    JobNotStarted {
        #[schemars(with = "Vec<String>")]
        env: Vec<wamn_registry::EnvName>,
        completed: Vec<super::EnvJob>,
    },
    ApplyInProgress {},
    AuthorizationUnknown {},
    ConnectionChanged {},
    ConnectionExists {},
    ExchangeFailed {
        reason: String,
    },
    ProviderRefused {
        error: String,
    },
    BindingRefused {
        field: Value,
    },
    CdnHostRequired {
        field: Value,
    },
    ConnectionInactive {
        field: Value,
    },
    CredentialKeyUnavailable {
        field: Value,
    },
    CounterAssignedPerKey {
        field: Value,
    },
    CounterNotFound {
        field: Value,
    },
    DeploymentInProgress {
        field: Value,
    },
    EnvNotFound {
        field: Value,
    },
    LocalOnlyConnectionRequiresLocalTarget {
        field: Value,
        reason: Value,
    },
    FileNotFound {
        field: Value,
    },
    FilePrivate {
        field: Value,
    },
    FileReferenced {
        field: Value,
    },
    IdempotencyConflict {
        field: Value,
    },
    ImmutableField {
        field: Value,
    },
    InvalidInput {
        field: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Ipv6AuthorityNotSupported {
        field: Value,
        reason: Value,
    },
    NotFound {
        field: Value,
    },
    OperationNotGrantable {
        field: Value,
    },
    PatternCounterChanged {
        field: Value,
    },
    PatternFieldsAdded {
        field: Value,
    },
    PatternRequiresBareCounter {
        field: Value,
    },
    PermissionDenied {
        operation: Value,
    },
    PermissionNotHeld {
        field: Value,
    },
    ProjectExists {
        field: Value,
    },
    ProjectNotFound {
        field: Value,
    },
    Referenced {
        field: Value,
    },
    RoleNotFound {
        field: Value,
    },
    SequenceNotFound {
        field: Value,
    },
    UnsupportedAuthType {
        field: Value,
    },
    UserInAnotherOrg {
        field: Value,
    },
    UserNotActive {
        field: Value,
    },
    UserNotFound {
        field: Value,
    },
    UserWriteIncomplete {},
    UserRefused {
        field: Value,
    },
    WorkflowNotEnabled {
        field: Value,
    },
    WorkflowPathTaken {
        path: Value,
    },
    WorkflowVersionExists {},
    WorkflowVersionNotFound {},
}
