//! Native input and outcome values for the route table.

use super::{ConnectionSummary, nullable, nullable_enum, present};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionListResult {
    pub connections: Vec<ConnectionSummary>,
}

/// Query fields that accompany a streamed file upload.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilePutRequest {
    pub binding: wamn_package::canonical_name::CanonicalName,
    pub name: String,
}

/// The file created by a streamed upload.
#[derive(Debug, Serialize)]
pub struct FilePutResult {
    pub file_id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileDeleteRequest {
    #[schemars(with = "String")]
    pub app: wamn_registry::AppName,
    pub file_id: uuid::Uuid,
    #[schemars(with = "String")]
    pub binding: wamn_package::canonical_name::CanonicalName,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileDeleteResult {
    pub file_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FileExposeRequestExposure {
    Private,
    App,
    Public,
}

impl FileExposeRequestExposure {
    /// The value stored in the file catalog.
    pub fn literal(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::App => "app",
            Self::Public => "public",
        }
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileExposeRequest {
    #[schemars(with = "String")]
    pub app: wamn_registry::AppName,
    pub file_id: uuid::Uuid,
    #[schemars(with = "String")]
    pub binding: wamn_package::canonical_name::CanonicalName,
    pub exposure: FileExposeRequestExposure,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileExposeResult {
    pub file_id: String,
    pub exposure: FileExposeRequestExposure,
    #[schemars(schema_with = "nullable::<String>")]
    pub url: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileGetRequest {
    #[schemars(with = "String")]
    pub app: wamn_registry::AppName,
    pub file_id: uuid::Uuid,
}

const FILE_LOOKUP_MAX_IDS: usize = 100;

/// IDs whose metadata the caller needs.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileLookupRequest {
    #[schemars(length(min = 1, max = "FILE_LOOKUP_MAX_IDS"))]
    #[serde(deserialize_with = "file_lookup_ids")]
    pub ids: Vec<uuid::Uuid>,
}

fn file_lookup_ids<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Vec<uuid::Uuid>, D::Error> {
    let ids = Vec::deserialize(input)?;
    if (1..=FILE_LOOKUP_MAX_IDS).contains(&ids.len()) {
        Ok(ids)
    } else {
        Err(serde::de::Error::custom(format_args!(
            "expected 1 to {FILE_LOOKUP_MAX_IDS} file IDs, got {}",
            ids.len()
        )))
    }
}

/// One file's metadata from the calling application.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileLookupResultFile {
    pub id: uuid::Uuid,
    pub name: String,
    pub media_type: String,
    pub size: i64,
    pub created_at: String,
}

/// Metadata for the requested files that belong to the calling application.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileLookupResult {
    pub files: Vec<FileLookupResultFile>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NumberCounterSetRequest {
    #[schemars(with = "String")]
    pub app: wamn_registry::AppName,
    pub sequence: String,
    pub counter: String,
    pub key: String,
    pub value: i64,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NumberCounterSetResult {
    pub value: i64,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NumberSequenceSetRequest {
    #[schemars(with = "String")]
    pub app: wamn_registry::AppName,
    pub sequence: String,
    pub pattern: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NumberSequenceSetResult<P = String> {
    pub pattern: P,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionGrantRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    pub role: String,
    #[schemars(with = "String")]
    pub operation: wamn_package::canonical_name::CanonicalName,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionGrantResult {
    #[schemars(with = "i32")]
    pub rows_added: u64,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionListRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    #[schemars(title = "Role")]
    pub role: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Each flag is a separate native wire field"
)]
pub struct PermissionListResultOperation {
    #[schemars(title = "Operation")]
    pub operation: String,
    pub apps: Vec<String>,
    pub host_route: bool,
    pub served: bool,
    pub grantable: bool,
    pub admin_only: bool,
    #[schemars(title = "Selected")]
    pub selected: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionListResult {
    #[schemars(title = "Role")]
    pub role: String,
    pub admin: bool,
    pub operations: Vec<PermissionListResultOperation>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionMineResult {
    pub admin: bool,
    pub permissions: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionRevokeResult {}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleCreateResult {
    pub created: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleDeactivateResult {
    pub deactivated: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleActivateResult {
    pub activated: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleListResultRole {
    pub name: String,
    #[schemars(title = "State")]
    pub active: bool,
    #[schemars(title = "Admin")]
    pub admin: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleListResult {
    #[schemars(title = "Role")]
    pub roles: Vec<RoleListResultRole>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserRoleListResultUser {
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    #[schemars(title = "User ID")]
    pub id: String,
    #[schemars(title = "Type")]
    pub r#type: String,
    #[schemars(title = "Email")]
    pub email: String,
    #[schemars(schema_with = "nullable::<String>")]
    #[schemars(title = "User name")]
    pub display_name: Option<String>,
    #[schemars(title = "Role")]
    pub roles: Vec<String>,
    pub admin_covered: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserRoleListResult {
    pub users: Vec<UserRoleListResultUser>,
}

/// One project user, service principal, or platform principal.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppUserLookupResultUser {
    pub id: uuid::Uuid,
    #[serde(rename = "type")]
    pub type_: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub display_name: Option<String>,
    pub active: bool,
}

/// The project users in email and ID order.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppUserLookupResult {
    pub users: Vec<AppUserLookupResultUser>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserRoleGrantRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    #[schemars(title = "User")]
    #[schemars(with = "String")]
    pub user_id: wamn_principal::PrincipalId,
    #[schemars(title = "Role")]
    pub role: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserRoleGrantResult {
    pub granted: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserRoleRevokeResult {
    pub revoked: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowAuthorRequest {
    pub graph: Value,
    #[schemars(schema_with = "nullable::<String>")]
    pub execution_role: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowAuthorResult {
    pub result: Value,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDisableRequest {
    #[schemars(with = "String")]
    pub workflow_id: wamn_package::canonical_name::CanonicalName,
    pub version: i32,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub enum WorkflowRunAs {
    #[serde(rename = "admin")]
    Admin,
    #[serde(rename = "workflow")]
    Workflow,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowRunRequest {
    #[schemars(with = "String")]
    pub workflow_id: wamn_package::canonical_name::CanonicalName,
    pub run_as: WorkflowRunAs,
    pub input_json: Value,
    #[schemars(with = "String")]
    pub idempotency_key: wamn_package::canonical_name::CanonicalName,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowRunResult {
    pub run_id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApiServiceCreateRequest {
    pub project: String,
    pub env: String,
    pub name: String,
    pub display_name: String,
    #[schemars(with = "Vec<String>")]
    pub roles: Vec<wamn_role::RoleName>,
    pub lifetime_seconds: u64,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApiServiceCreateResult {
    pub principal_id: String,
    pub token: String,
    pub token_prefix: String,
    pub created_at: String,
    pub expires_at: String,
}

impl std::fmt::Debug for ApiServiceCreateResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiServiceCreateResult")
            .finish_non_exhaustive()
    }
}

/// Access to the org registry. A registry without authentication has no credentials.
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegistryTokenIssueResult {
    /// The org origin at the address that a publishing machine uses.
    pub registry: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

impl std::fmt::Debug for RegistryTokenIssueResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryTokenIssueResult")
            .field("registry", &self.registry)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionAppRequest {
    pub project: String,
    pub env: String,
    pub name: String,
    #[schemars(with = "String")]
    pub app: wamn_registry::AppName,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EdgeDeviceCreateRequest {
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub allowed_apps: Vec<wamn_registry::AppName>,
    #[serde(flatten)]
    pub service: ApiServiceCreateRequest,
    pub public_key: String,
}

impl std::fmt::Debug for EdgeDeviceCreateRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EdgeDeviceCreateRequest")
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EdgeDeviceCreateResult {
    #[serde(flatten)]
    pub service: ApiServiceCreateResult,
    pub jwt: String,
}

impl std::fmt::Debug for EdgeDeviceCreateResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EdgeDeviceCreateResult")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EdgeDeviceListResult {
    pub devices: Vec<EdgeDeviceListResultDevice>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EdgeDeviceListResultDevice {
    #[schemars(title = "Device")]
    pub name: String,
    #[schemars(title = "Display name")]
    pub display_name: String,
    #[schemars(title = "State")]
    pub state: EdgeDeviceState,
    #[schemars(title = "Allowed apps")]
    pub allowed_apps: Vec<String>,
    #[schemars(schema_with = "nullable::<String>")]
    #[schemars(title = "Login expiry")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum EdgeDeviceState {
    Active,
    Inactive,
    Revoked,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EdgeDeviceRevokeRequest {
    pub project: String,
    pub env: String,
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppDeployRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    #[schemars(title = "Release digest")]
    pub release: String,
    #[schemars(title = "Application")]
    #[schemars(with = "String")]
    pub app: wamn_registry::AppName,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppDeployResult {
    pub job: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppRollbackRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    #[schemars(title = "Application")]
    #[schemars(with = "String")]
    pub app: wamn_registry::AppName,
    #[schemars(title = "Revision")]
    pub revision: Option<std::num::NonZeroU32>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppStopRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    #[schemars(title = "Application")]
    #[schemars(with = "String")]
    pub app: wamn_registry::AppName,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CaptureGapCloseRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionAuthorizeRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    pub name: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionAuthorizeResult {
    pub authorization_url: String,
}

impl std::fmt::Debug for ConnectionAuthorizeResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionAuthorizeResult")
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionFinishAuthorizationRequest {
    pub state: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub code: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub error: Option<String>,
}

impl std::fmt::Debug for ConnectionFinishAuthorizationRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionFinishAuthorizationRequest")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionFinishAuthorizationResult {
    pub project: String,
    pub env: String,
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionCopyRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    pub name: String,
    #[schemars(with = "String")]
    pub source_env: wamn_registry::EnvName,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionActivateRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    pub name: String,
    pub credential: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionStatusResult {
    pub name: String,
    pub principal_id: String,
    pub id: String,
    pub env: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionSetCredentialRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    pub name: String,
    pub credential: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionTestRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    pub name: String,
    pub parameters: Value,
    #[schemars(schema_with = "nullable::<String>")]
    pub credential: Option<String>,
    #[schemars(schema_with = "nullable::<i32>")]
    pub version: Option<i32>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionWriteRequest {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "i64", range(min = 0))]
    pub expected_generation: Option<i64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub log_level: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "bool")]
    pub log_payload: Option<bool>,
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    pub name: String,
    #[schemars(schema_with = "nullable::<String>")]
    pub authority: Option<String>,
    pub parameters: Value,
    #[schemars(schema_with = "nullable::<String>")]
    pub credential: Option<String>,
    pub integration_type: String,
    pub auth_type: String,
    #[schemars(schema_with = "nullable::<String>")]
    pub external_system: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ControlMineRequest {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "i32")]
    pub limit: Option<i32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ControlMineResultProject {
    #[schemars(title = "Project")]
    pub project: String,
    #[schemars(title = "Admin environments")]
    pub admin_envs: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ControlMineResult {
    #[schemars(title = "Org admin")]
    pub org_admin: bool,
    pub projects: Vec<ControlMineResultProject>,
    #[schemars(schema_with = "nullable::<String>")]
    pub next_cursor: Option<String>,
    #[schemars(schema_with = "nullable::<i32>")]
    pub total: Option<i32>,
}

/// The application that a member selects across the org's environments.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppChoice {
    pub project: String,
    pub app: String,
}

/// An application that a member can open in one environment.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListedApp {
    pub env: String,
    pub prod: bool,
    pub project: String,
    pub app: String,
    pub url: String,
}

/// The member's eligible apps and their default when it is still eligible.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppMineResult {
    #[schemars(schema_with = "nullable::<AppChoice>")]
    pub default: Option<AppChoice>,
    pub apps: Vec<ListedApp>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvConfigureRequest {
    pub project: String,
    pub env: String,
    #[schemars(schema_with = "super::env_file_schema")]
    pub document: Value,
    #[schemars(schema_with = "nullable::<String>")]
    pub app: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvDocumentRequest {
    pub env: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct EnvDocumentResult(#[schemars(schema_with = "super::env_file_schema")] pub Value);

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectEnvRestoreRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    #[schemars(schema_with = "nullable::<String>")]
    pub to: Option<String>,
    #[schemars(schema_with = "nullable::<String>")]
    pub confirm: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectEnvDeactivateRequest {
    pub project: String,
    pub env: String,
    #[serde(default)]
    pub data: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvListRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "i32")]
    pub limit: Option<i32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub enum EnvListResultEnvState {
    #[serde(rename = "active")]
    Active,
    #[serde(rename = "inactive")]
    Inactive,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvListResultEnv {
    pub name: String,
    #[schemars(title = "State")]
    pub state: EnvListResultEnvState,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvListResult {
    pub envs: Vec<EnvListResultEnv>,
    #[schemars(schema_with = "nullable::<String>")]
    pub next_cursor: Option<String>,
    #[schemars(schema_with = "nullable::<i32>")]
    pub total: Option<i32>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvOperationStatusRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    pub job: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvOperationStatusResult {
    pub job: String,
    #[schemars(title = "State")]
    pub state: String,
    #[schemars(title = "Log tail")]
    pub log: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvStatusResultRollout {
    pub replicas: i32,
    pub updated_replicas: i32,
    pub ready_replicas: i32,
    pub available_replicas: i32,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvStatusResultWorkloadCondition {
    #[schemars(title = "Condition")]
    pub r#type: String,
    #[schemars(title = "State")]
    pub status: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvStatusResultWorkload {
    #[schemars(title = "Workload")]
    pub name: String,
    #[schemars(schema_with = "nullable::<String>")]
    #[schemars(title = "Application")]
    pub app: Option<String>,
    #[schemars(title = "Package digest")]
    pub package_digest: String,
    #[schemars(range(min = 1))]
    #[schemars(title = "Revision")]
    pub revision: u32,
    #[schemars(title = "Conditions")]
    pub conditions: Vec<EnvStatusResultWorkloadCondition>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
pub enum BackupProblem {
    ClusterMissing,
    ArchivingFailed,
    BackupFailed,
    ReadFailed,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvStatusResultBackup {
    pub enabled: bool,
    #[schemars(schema_with = "nullable::<String>")]
    pub last_success: Option<String>,
    #[schemars(schema_with = "nullable::<bool>")]
    pub archiving: Option<bool>,
    #[schemars(schema_with = "nullable_enum::<BackupProblem>")]
    pub problem: Option<BackupProblem>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvStatusResult {
    #[schemars(title = "Database backup")]
    pub backup: EnvStatusResultBackup,
    #[schemars(title = "Host replicas")]
    pub rollout: EnvStatusResultRollout,
    #[schemars(title = "Workloads")]
    pub workloads: Vec<EnvStatusResultWorkload>,
    #[schemars(schema_with = "nullable::<i32>")]
    #[schemars(title = "Users with a role")]
    pub users_with_role: Option<i32>,
    #[schemars(schema_with = "nullable::<i32>")]
    #[schemars(title = "Roles")]
    pub roles: Option<i32>,
    #[schemars(schema_with = "nullable::<i32>")]
    #[schemars(title = "Memberships")]
    pub memberships: Option<i32>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalSystemDeleteResult {
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalSystemListResult {
    pub external_systems: Vec<ExternalSystemListResultExternalSystem>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalSystemListResultExternalSystem {
    pub id: String,
    #[schemars(title = "External system")]
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntegrationTypeListRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntegrationTypeListResult {
    pub integration_types: Vec<IntegrationTypeListResultIntegrationType>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntegrationTypeListResultIntegrationType {
    #[schemars(title = "Integration type")]
    pub code: String,
    pub runtime_type: String,
    pub local_only: bool,
    pub versions: Vec<IntegrationTypeListResultVersion>,
    pub auth_types: Vec<IntegrationTypeListResultAuthType>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntegrationTypeListResultVersion {
    pub integration_type: String,
    pub version: i32,
    #[schemars(schema_with = "nullable::<String>")]
    pub digest: Option<String>,
    pub parameter_schema: Value,
    pub operations: String,
    pub exports: Vec<String>,
    pub write_interfaces: Vec<String>,
    pub published_at: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntegrationTypeListResultAuthType {
    pub code: String,
    #[schemars(title = "Authentication type")]
    pub title: String,
    pub parameter_schema: Value,
    #[schemars(schema_with = "nullable::<Value>")]
    pub credential_schema: Option<Value>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemberGrantRequest {
    #[schemars(with = "String")]
    #[schemars(title = "Project")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    #[schemars(title = "Environment")]
    pub env: wamn_registry::EnvName,
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    #[schemars(title = "User ID")]
    pub principal_id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemberGrantResult {
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    pub principal_id: String,
    pub project: String,
    pub env: String,
    pub member: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemberListRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "i32")]
    pub limit: Option<i32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub cursor: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub env: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemberListResultMember {
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    #[schemars(title = "User ID")]
    pub principal_id: String,
    #[schemars(title = "Email")]
    pub email: String,
    #[schemars(title = "Display name")]
    pub display_name: String,
    #[schemars(title = "Org admin")]
    pub org_admin: bool,
    #[schemars(title = "Admin environments")]
    pub admin_envs: Vec<String>,
    #[schemars(title = "Memberships")]
    pub envs: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemberListResult {
    pub members: Vec<MemberListResultMember>,
    #[schemars(schema_with = "nullable::<String>")]
    pub next_cursor: Option<String>,
    #[schemars(schema_with = "nullable::<i32>")]
    pub total: Option<i32>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrgAdminGrantRequest {
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    pub principal_id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrgAdminGrantResult {
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    pub principal_id: String,
    pub org_admin: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatIssueRequest {
    pub project: String,
    pub env: String,
    #[schemars(with = "String")]
    pub principal_id: wamn_principal::PrincipalId,
    pub label: String,
    pub lifetime_seconds: u64,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatListRequest {
    pub project: String,
    pub env: String,
    #[schemars(with = "String")]
    pub principal_id: wamn_principal::PrincipalId,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatListResult {
    pub pats: Value,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatRevokeRequest {
    pub project: String,
    pub env: String,
    pub token_prefix: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectAdminGrantRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    pub principal_id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectAdminGrantResult {
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    pub principal_id: String,
    pub project: String,
    pub env: String,
    pub project_admin: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectListResultProject {
    #[schemars(with = "String")]
    pub name: wamn_registry::ProjectId,
    #[schemars(title = "State")]
    pub active: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectListResult {
    pub projects: Vec<ProjectListResultProject>,
    #[schemars(schema_with = "nullable::<String>")]
    pub next_cursor: Option<String>,
    #[schemars(schema_with = "nullable::<i32>")]
    pub total: Option<i32>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaDiffRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    #[schemars(title = "Application")]
    #[schemars(with = "String")]
    pub app: wamn_registry::AppName,
    #[schemars(title = "Release digest")]
    pub release: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServicePrincipalCreateRequest {
    pub project: String,
    pub env: String,
    pub subject: String,
    pub display_name: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServicePrincipalCreateResult {
    pub principal_id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServicePrincipalDisableResult {
    pub principal_id: String,
    pub status: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserActivateResult {
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    pub principal_id: String,
    pub status: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserCreateRequest {
    pub email: String,
    pub display_name: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserCreateResult {
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    pub principal_id: String,
    pub enrolled: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserInviteRequest {
    #[schemars(title = "Email")]
    pub email: String,
    #[schemars(title = "Display name")]
    pub display_name: String,
    #[serde(default)]
    pub org_admin: bool,
    #[serde(default)]
    pub project_admins: Vec<super::EnvRequest>,
    #[serde(default)]
    pub memberships: Vec<super::EnvRequest>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserInviteResult {
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    pub principal_id: String,
    pub enrolled: bool,
    pub invited: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserListResultUser {
    #[schemars(regex(
        pattern = r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    ))]
    #[schemars(title = "User ID")]
    pub principal_id: String,
    #[schemars(title = "Email")]
    pub email: String,
    #[schemars(title = "Display name")]
    pub display_name: String,
    #[schemars(title = "State")]
    pub status: String,
    pub principal_status: String,
    #[schemars(title = "Org admin")]
    pub org_admin: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserListResult {
    pub users: Vec<UserListResultUser>,
    #[schemars(schema_with = "nullable::<String>")]
    pub next_cursor: Option<String>,
    #[schemars(schema_with = "nullable::<i32>")]
    pub total: Option<i32>,
}

/// Read one user's access, with optional project scope and paging.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserAccessRequest {
    #[schemars(with = "String")]
    pub principal_id: wamn_principal::PrincipalId,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub project: Option<wamn_registry::ProjectId>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "i32")]
    pub limit: Option<i32>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String")]
    pub cursor: Option<String>,
}

/// An environment and the user's effective membership in it.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserAccessEnv {
    pub name: String,
    pub state: EnvListResultEnvState,
    pub member: bool,
    pub admin: bool,
}

/// The user's access in a project the caller can administer.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserAccessProject {
    pub project: String,
    pub state: EnvListResultEnvState,
    pub envs: Vec<UserAccessEnv>,
}

/// The addressed user and one page of projects in the caller's scope.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserAccessResult {
    #[schemars(schema_with = "nullable::<UserListResultUser>")]
    pub user: Option<UserListResultUser>,
    pub projects: Vec<UserAccessProject>,
    #[schemars(schema_with = "nullable::<String>")]
    pub next_cursor: Option<String>,
    #[schemars(schema_with = "nullable::<i32>")]
    pub total: Option<i32>,
    /// A change in org admin authority resets the project page.
    pub restarted: bool,
}
