//! The fixed routes that the host runs itself
//! (docs/architecture/execution.md#host-run-routes).
//!
//! A host route has the operation contract, request envelope, result shape,
//! limits and CSRF treatment of any route, but the host serves it with a
//! fixed handler instead of a guest component. The platform builds the routes
//! of each set, and a serving manifest records only which sets it serves.
//!
//! Each route derives its operation token and attachment ID from the native
//! package identity. JSON routes also derive their path from the route prefix.

use crate::host_wire::{
    ApiServiceCreateRequest, ApiServiceCreateResult, AppChoice, AppDeployRequest, AppDeployResult,
    AppMineResult, AppRollbackRequest, AppStopRequest, CaptureGapCloseRequest,
    ConnectionActivateRequest, ConnectionAppRequest, ConnectionAuthorizeRequest,
    ConnectionAuthorizeResult, ConnectionCopyRequest, ConnectionFinishAuthorizationRequest,
    ConnectionFinishAuthorizationResult, ConnectionGetResult, ConnectionListResult,
    ConnectionSetCredentialRequest, ConnectionStatusResult, ConnectionSummary, ConnectionTest,
    ConnectionTestRequest, ConnectionWriteRequest, ControlMineRequest, ControlMineResult,
    DeclaredRefusal, EdgeDeviceCreateRequest, EdgeDeviceCreateResult, EdgeDeviceRevokeRequest,
    Empty, EnvConfigureRequest, EnvDocumentRequest, EnvDocumentResult, EnvListRequest,
    EnvListResult, EnvOperationStatusRequest, EnvOperationStatusResult, EnvRequest, EnvStatus,
    EnvStatusResult, ExternalSystemDeleteResult, ExternalSystemListResult, FileDeleteRequest,
    FileDeleteResult, FileExposeRequest, FileExposeResult, FileGetRequest, FilePutRequest,
    FilePutResult, IntegrationTypeListRequest, IntegrationTypeListResult, MemberGrantRequest,
    MemberGrantResult, MemberListRequest, MemberListResult, NumberCounterSetRequest,
    NumberCounterSetResult, NumberSequenceSetRequest, NumberSequenceSetResult,
    OrgAdminGrantRequest, OrgAdminGrantResult, PatIssueRequest, PatListRequest, PatListResult,
    PatRevokeRequest, PermissionGrantRequest, PermissionGrantResult, PermissionListRequest,
    PermissionListResult, PermissionMineResult, PermissionRevokeResult, ProjectAdminGrantRequest,
    ProjectAdminGrantResult, ProjectCreateRequest, ProjectCreated, ProjectEnvDeactivateRequest,
    ProjectEnvRestoreRequest, ProjectListResult, ProjectRequest, ProjectStatus,
    RegistryTokenIssueResult, RoleActivateResult, RoleCreateResult, RoleDeactivateResult,
    RoleListResult, SchemaDiffRequest, ServicePrincipalCreateRequest, ServicePrincipalCreateResult,
    ServicePrincipalDisableResult, UserAccessRequest, UserAccessResult, UserActivateResult,
    UserCreateRequest, UserCreateResult, UserInviteRequest, UserInviteResult, UserListResult,
    UserRoleGrantRequest, UserRoleGrantResult, UserRoleListResult, UserRoleRevokeResult,
    WorkflowAuthorRequest, WorkflowAuthorResult, WorkflowDisableRequest, WorkflowRunRequest,
    WorkflowRunResult, env_file_components, schema, schemas,
};
use crate::host_wire::{
    AppUserLookupResult, ConnectionEventsRequest, ConnectionEventsResult, EdgeDeviceListResult,
    FileLookupRequest, FileLookupResult, LogReadRequest, LogReadResult,
};
use crate::{route_attachment_id, route_path};
use RefusalSource::{MalformedInput, PermissionDenied, TransactionInvariant};
use std::collections::BTreeMap;
use std::sync::LazyLock;
use wamn_package::canonical_name::CanonicalName;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use wamn_package::{AttachmentAuthPolicy, OperationType};
use wamn_package::{CONTROL_PACKAGE_ID, operation_token_from_wit_name, sealed_operation_reference};

const PACKAGE: &str = CONTROL_PACKAGE_ID;
const VERSION: &str = "0.10.0";
const PATH_PREFIX: &str = "/wamn_control/";
static PACKAGE_WIT_NAME: LazyLock<String> = LazyLock::new(|| PACKAGE.replace('_', "-"));

/// The authored version of the host route contract.
fn host_route_version() -> &'static wamn_package::package_version::PackageVersion {
    static PARSED_VERSION: LazyLock<wamn_package::package_version::PackageVersion> =
        LazyLock::new(|| VERSION.parse().expect("fixed native package version"));
    &PARSED_VERSION
}

/// Whether a stable operation reference or sealed operation id names a host
/// route. Most host routes are fixed to `admin` or to every member, so no
/// authored role holds one (docs/architecture/execution.md#host-run-routes). A
/// [`HostRouteAuthority::Granted`] route is the exception: see
/// [`is_granted_host_route_operation`].
pub fn is_host_route_operation(operation: &str) -> bool {
    operation
        .split_once(':')
        .is_some_and(|(package, _)| package == PACKAGE_WIT_NAME.as_str())
}

/// Whether a stable operation reference or sealed operation id names a host
/// route that an authored role holds through a stored permission row
/// ([`HostRouteAuthority::Granted`]), such as `number_counter.set`.
pub fn is_granted_host_route_operation(operation: &str) -> bool {
    ATTACHMENTS
        .values()
        .flat_map(BTreeMap::values)
        .any(|attachment| {
            attachment.route.authority == HostRouteAuthority::Granted
                && (attachment.reference == operation || attachment.operation.as_str() == operation)
        })
}

/// The path prefix of JSON host routes, with its closing `/`. Publish
/// refuses an authored route under it.
pub const fn host_route_path_prefix() -> &'static str {
    PATH_PREFIX
}

/// One fixed contract of host routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostRouteSet {
    /// The application administration contract, served under every
    /// application audience against that environment's database.
    App,
    /// The org and project administration contract of the control serving
    /// root.
    Control,
}

/// Who may call one host route, beside a valid credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostRouteAuthority {
    /// Every authenticated caller of the route set.
    Member,
    /// A holder of the application role `admin`.
    Admin,
    /// A holder of `org-admin` in the token's org. The handler tests the
    /// role, again in its write transaction.
    OrgAdmin,
    /// A holder of `org-admin` in the token's org or of `project-admin` in
    /// any environment of any project in that org.
    OrgOrProjectAdmin,
    /// A holder of `org-admin` in the token's org, or of `project-admin` in
    /// each requested environment of the project. The handler tests the role,
    /// again in its write transaction.
    ProjectAdmin,
    /// An org admin or an admin of any environment of the requested project.
    AnyEnvAdmin,
    /// A holder of `admin`, or of an authored role that holds the route's
    /// operation as a stored permission row, as for a package operation.
    /// `permission.grant` gives the operation to a role.
    Granted,
}

impl HostRouteAuthority {
    /// Whether an application hostname can serve this control route.
    pub const fn served_on_application_host(self) -> bool {
        match self {
            Self::Member => true,
            Self::Admin
            | Self::OrgAdmin
            | Self::OrgOrProjectAdmin
            | Self::ProjectAdmin
            | Self::AnyEnvAdmin
            | Self::Granted => false,
        }
    }
}

/// One fixed host route.
#[derive(Debug)]
pub struct HostRoute {
    pub operation: HostOperation,
    pub type_: OperationType,
    pub authority: HostRouteAuthority,
    method: &'static str,
    schemas: Option<fn() -> (Value, Value)>,
    refusals: &'static [RefusalSource],
}

impl HostRoute {
    /// Whether this operation is served only on its native HTTP path.
    pub fn is_native_only(&self) -> bool {
        self.schemas.is_none()
    }
}

/// The request and result types of one host route.
#[derive(Debug)]
pub struct HostRouteContract<I, O>(std::marker::PhantomData<fn(I) -> O>);

impl<I: serde::de::DeserializeOwned, O: Serialize> HostRouteContract<I, O> {
    /// Decode the request value after the transport removes its envelope.
    pub fn parse<'de, D: serde::Deserializer<'de>>(&self, input: D) -> Result<I, D::Error> {
        I::deserialize(input)
    }

    /// Encode a successful result before the transport adds its envelope.
    pub fn answer(&self, value: O) -> serde_json::Result<Value> {
        serde_json::to_value(value)
    }
}

macro_rules! host_routes {
    ($(
        $variant:ident ($contract:ident, $input:ty, $output:ty $(, $protocol:ident)?):
        $set:ident, $name:literal, $type:ident, $method:literal, $authority:ident,
        $refusals:expr;
    )+) => {
        /// A host operation in the application or control route set.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum HostOperation {
            $($variant,)+
        }

        impl HostOperation {
            /// The model and action as a package operation names them.
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }

            /// The audience that serves this operation.
            pub fn set(self) -> HostRouteSet {
                match self {
                    $(Self::$variant => HostRouteSet::$set,)+
                }
            }

            /// Whether this operation serves the JSON file contract.
            pub fn is_file_json(self) -> bool {
                matches!(self, Self::FileGet | Self::FileLookup | Self::FileDelete | Self::FileExpose)
            }
        }

        /// Typed contracts for host operations.
        pub mod host_operations {
            use super::*;
            $(pub const $contract: HostRouteContract<$input, $output> =
                HostRouteContract(std::marker::PhantomData);)+
        }

        const ROUTES: &[HostRoute] = &[
            $(HostRoute {
                operation: HostOperation::$variant,
                type_: OperationType::$type,
                authority: HostRouteAuthority::$authority,
                method: $method,
                schemas: host_routes!(@schemas $input, $output $(, $protocol)?),
                refusals: $refusals,
            },)+
        ];
    };
    (@schemas $input:ty, $output:ty, native) => { None };
    (@schemas $input:ty, $output:ty) => { Some(schemas::<$input, $output>) };
}

#[derive(Debug)]
enum RefusalSource {
    MalformedInput(&'static str, Option<&'static str>),
    PermissionDenied,
    TransactionInvariant(&'static str, Option<&'static str>),
}

impl RefusalSource {
    fn parts(&self) -> (&'static str, Option<&'static str>, &'static str) {
        match *self {
            Self::MalformedInput(code, text) => (code, text, "malformed_input"),
            Self::PermissionDenied => ("permission_denied", None, "permission_denied"),
            Self::TransactionInvariant(code, text) => (code, text, "transaction_invariant"),
        }
    }
}

const USER_WRITE_INCOMPLETE_TEXT: &str =
    "The membership changed. Retry the same request to finish updating the login and applications.";
const APP_WRITE_INCOMPLETE_TEXT: &str =
    "The application rows stopped at this environment. The completed environments are done.";
pub const JOB_NOT_STARTED_TEXT: &str =
    "The project flag changed. The listed environments have no Job. Run the command again.";
const ROLE_WRITE_INCOMPLETE_TEXT: &str =
    "Control could not read the project database login. Nothing changed.";
const ADMIN_FIXED_TEXT: &str =
    "The built-in admin role always stays active and holds every operation.";
const ROLE_NOT_FOUND_TEXT: &str = "This role does not exist.";
const ROLE_MISSING_OR_INACTIVE_TEXT: &str = "This role is missing or inactive.";
const APP_USER_NOT_FOUND_TEXT: &str = "The application has no such user.";
const SEQUENCE_NOT_FOUND_TEXT: &str = "The application has no number sequence of this name.";
const SET_CONFLICT_TEXT: &str = "This request id was used for a different set.";
const USER_IN_ANOTHER_ORG_TEXT: &str = "The user already belongs to another org.";
const USER_REFUSED_TEXT: &str =
    "Identity refused the user of this email, for example a disabled user.";
const ENV_NOT_FOUND_TEXT: &str = "This environment is not an environment of the org.";
const PROJECT_NOT_FOUND_TEXT: &str = "This project is not a project of the org.";
const ORG_USER_NOT_FOUND_TEXT: &str = "The org has no such user.";
const USER_NOT_ACTIVE_TEXT: &str = "The user is not an active member of the org.";
const ADMIN_COVERED_TEXT: &str =
    "The user holds org-admin or project-admin, which covers this grant. Revoke that first.";

const JOB_REFUSALS: &[RefusalSource] = &[
    TransactionInvariant("env_not_found", None),
    TransactionInvariant("invalid_input", None),
    TransactionInvariant("not_found", None),
    PermissionDenied,
];

const FILE_REFUSALS: &[RefusalSource] = &[
    TransactionInvariant("binding_refused", None),
    TransactionInvariant("cdn_host_required", None),
    TransactionInvariant("file_not_found", None),
    TransactionInvariant("file_private", None),
    TransactionInvariant("file_referenced", None),
    MalformedInput("invalid_input", None),
    PermissionDenied,
];

const CREDENTIAL_KEY_UNAVAILABLE: RefusalSource = TransactionInvariant(
    "credential_key_unavailable",
    Some("The environment has no available key for connection credentials."),
);

const INTEGRATION_REFUSALS: &[RefusalSource] = &[
    TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
    TransactionInvariant("deployment_in_progress", None),
    TransactionInvariant("immutable_field", None),
    TransactionInvariant("invalid_input", None),
    TransactionInvariant("ipv6_authority_not_supported", None),
    TransactionInvariant("not_found", None),
    PermissionDenied,
    TransactionInvariant("referenced", None),
    TransactionInvariant("unsupported_auth_type", None),
];

const PERMISSION_REFUSALS: &[RefusalSource] = &[PermissionDenied];

const ROLE_LIST_REFUSALS: &[RefusalSource] = &[
    TransactionInvariant("app_write_incomplete", Some(ROLE_WRITE_INCOMPLETE_TEXT)),
    MalformedInput("invalid_input", None),
    PermissionDenied,
];

const ROLE_REFUSALS: &[RefusalSource] = &[
    TransactionInvariant("app_write_incomplete", Some(ROLE_WRITE_INCOMPLETE_TEXT)),
    TransactionInvariant("admin_fixed", Some(ADMIN_FIXED_TEXT)),
    MalformedInput("invalid_input", None),
    PermissionDenied,
];

const LIST_REFUSALS: &[RefusalSource] = &[MalformedInput("invalid_input", None), PermissionDenied];

const MEMBER_REVOKE_REFUSALS: &[RefusalSource] = &[
    TransactionInvariant("admin_covered", Some(ADMIN_COVERED_TEXT)),
    TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
    MalformedInput("invalid_input", None),
    PermissionDenied,
];

const ENV_ACTIVATION_REFUSALS: &[RefusalSource] = &[
    TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
    TransactionInvariant("env_not_found", Some(ENV_NOT_FOUND_TEXT)),
    MalformedInput("invalid_input", None),
    PermissionDenied,
];

const PROJECT_ACTIVATION_REFUSALS: &[RefusalSource] = &[
    TransactionInvariant("job_not_started", Some(JOB_NOT_STARTED_TEXT)),
    TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
    MalformedInput("invalid_input", None),
    PermissionDenied,
    TransactionInvariant("project_not_found", Some(PROJECT_NOT_FOUND_TEXT)),
];

host_routes! {
    EnvConfigure(ENV_CONFIGURE, EnvConfigureRequest, AppDeployResult):
        Control, "env.configure", Command, "POST", OrgAdmin,
        JOB_REFUSALS;
    EnvDocument(ENV_DOCUMENT, EnvDocumentRequest, EnvDocumentResult):
        Control, "env.document", Get, "GET", OrgAdmin,
        &[
            TransactionInvariant("env_not_found", Some(ENV_NOT_FOUND_TEXT)),
            TransactionInvariant("not_found", Some("An environment without an assigned target requires exactly one active target.")),
            MalformedInput("invalid_input", None),
            PermissionDenied,
        ];
    ProjectEnvDeactivate(PROJECT_ENV_DEACTIVATE, ProjectEnvDeactivateRequest, AppDeployResult):
        Control, "project_env.deactivate", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    ProjectEnvRestore(PROJECT_ENV_RESTORE, ProjectEnvRestoreRequest, AppDeployResult):
        Control, "project_env.restore", Command, "POST", OrgAdmin,
        JOB_REFUSALS;
    EnvOperationStatus(ENV_OPERATION_STATUS, EnvOperationStatusRequest, EnvOperationStatusResult):
        Control, "env.operation_status", Get, "GET", ProjectAdmin,
        JOB_REFUSALS;
    ServicePrincipalCreate(SERVICE_PRINCIPAL_CREATE, ServicePrincipalCreateRequest, ServicePrincipalCreateResult):
        Control, "service_principal.create", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    ServicePrincipalDisable(SERVICE_PRINCIPAL_DISABLE, PatListRequest, ServicePrincipalDisableResult):
        Control, "service_principal.disable", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    PatIssue(PAT_ISSUE, PatIssueRequest, ApiServiceCreateResult):
        Control, "pat.issue", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    PatList(PAT_LIST, PatListRequest, PatListResult):
        Control, "pat.list", Get, "GET", ProjectAdmin,
        JOB_REFUSALS;
    PatRevoke(PAT_REVOKE, PatRevokeRequest, UserRoleRevokeResult):
        Control, "pat.revoke", Command, "POST", OrgAdmin,
        JOB_REFUSALS;
    FilePut(FILE_PUT, FilePutRequest, FilePutResult, native):
        App, "file.put", Command, "POST", Granted,
        &[];
    FileGet(FILE_GET, FileGetRequest, FileExposeResult):
        App, "file.get", Get, "GET", Granted,
        FILE_REFUSALS;
    FileLookup(FILE_LOOKUP, FileLookupRequest, FileLookupResult):
        App, "file.lookup", Get, "GET", Granted,
        &[MalformedInput("invalid_input", None), PermissionDenied];
    FileDelete(FILE_DELETE, FileDeleteRequest, FileDeleteResult):
        App, "file.delete", Command, "POST", Granted,
        FILE_REFUSALS;
    FileExpose(FILE_EXPOSE, FileExposeRequest, FileExposeResult):
        App, "file.expose", Command, "POST", Granted,
        FILE_REFUSALS;
    CaptureGapRecover(CAPTURE_GAP_RECOVER, CaptureGapCloseRequest, AppDeployResult):
        Control, "capture_gap.recover", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    CaptureGapClose(CAPTURE_GAP_CLOSE, CaptureGapCloseRequest, AppDeployResult):
        Control, "capture_gap.close", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    ApiServiceCreate(API_SERVICE_CREATE, ApiServiceCreateRequest, ApiServiceCreateResult):
        Control, "api_service.create", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    RegistryTokenIssue(REGISTRY_TOKEN_ISSUE, Empty, RegistryTokenIssueResult):
        Control, "registry_token.issue", Command, "POST", OrgOrProjectAdmin,
        LIST_REFUSALS;
    EdgeDeviceCreate(EDGE_DEVICE_CREATE, EdgeDeviceCreateRequest, EdgeDeviceCreateResult):
        Control, "edge_device.create", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    EdgeDeviceList(EDGE_DEVICE_LIST, CaptureGapCloseRequest, EdgeDeviceListResult):
        Control, "edge_device.list", Get, "GET", ProjectAdmin,
        JOB_REFUSALS;
    EdgeDeviceRevoke(EDGE_DEVICE_REVOKE, EdgeDeviceRevokeRequest, UserRoleRevokeResult):
        Control, "edge_device.revoke", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    ConnectionAppGrant(CONNECTION_APP_GRANT, ConnectionAppRequest, UserRoleGrantResult):
        Control, "connection_app.grant", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    ConnectionAppRevoke(CONNECTION_APP_REVOKE, ConnectionAppRequest, UserRoleRevokeResult):
        Control, "connection_app.revoke", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    AppStop(APP_STOP, AppStopRequest, AppDeployResult):
        Control, "app.stop", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    AppDeploy(APP_DEPLOY, AppDeployRequest, AppDeployResult):
        Control, "app.deploy", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    AppRollback(APP_ROLLBACK, AppRollbackRequest, AppDeployResult):
        Control, "app.rollback", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    SchemaDiff(SCHEMA_DIFF, SchemaDiffRequest, AppDeployResult):
        Control, "schema.diff", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    SchemaApply(SCHEMA_APPLY, AppDeployRequest, AppDeployResult):
        Control, "schema.apply", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    SchemaReset(SCHEMA_RESET, CaptureGapCloseRequest, AppDeployResult):
        Control, "schema.reset", Command, "POST", ProjectAdmin,
        JOB_REFUSALS;
    OperationStatus(OPERATION_STATUS, EnvOperationStatusRequest, EnvOperationStatusResult):
        Control, "operation.status", Get, "GET", ProjectAdmin,
        JOB_REFUSALS;
    IntegrationTypeList(INTEGRATION_TYPE_LIST, IntegrationTypeListRequest, IntegrationTypeListResult):
        Control, "integration_type.list", Get, "GET", AnyEnvAdmin,
        INTEGRATION_REFUSALS;
    ExternalSystemWrite(EXTERNAL_SYSTEM_WRITE, ConnectionAuthorizeRequest, ExternalSystemDeleteResult):
        Control, "external_system.write", Command, "POST", ProjectAdmin,
        INTEGRATION_REFUSALS;
    ExternalSystemList(EXTERNAL_SYSTEM_LIST, CaptureGapCloseRequest, ExternalSystemListResult):
        Control, "external_system.list", Get, "GET", ProjectAdmin,
        INTEGRATION_REFUSALS;
    ExternalSystemDelete(EXTERNAL_SYSTEM_DELETE, ConnectionAuthorizeRequest, ExternalSystemDeleteResult):
        Control, "external_system.delete", Command, "POST", ProjectAdmin,
        INTEGRATION_REFUSALS;
    ConnectionWrite(CONNECTION_WRITE, ConnectionWriteRequest, ConnectionSummary):
        Control, "connection.write", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("connection_exists", Some("A connection with this name exists.")),
            TransactionInvariant("connection_changed", Some("The connection changed after you opened it. Load it again.")),
            CREDENTIAL_KEY_UNAVAILABLE,
            TransactionInvariant("deployment_in_progress", None),
            TransactionInvariant(
                "local_only_connection_requires_local_target",
                Some("local_only connections belong to local targets."),
            ),
            TransactionInvariant("immutable_field", None),
            TransactionInvariant("invalid_input", None),
            TransactionInvariant("ipv6_authority_not_supported", None),
            TransactionInvariant("not_found", None),
            PermissionDenied,
            TransactionInvariant("referenced", None),
        ];
    ConnectionAuthorize(CONNECTION_AUTHORIZE, ConnectionAuthorizeRequest, ConnectionAuthorizeResult):
        Control, "connection.authorize", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("connection_inactive", None),
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            CREDENTIAL_KEY_UNAVAILABLE,
            TransactionInvariant("deployment_in_progress", None),
            TransactionInvariant("immutable_field", None),
            TransactionInvariant("invalid_input", None),
            TransactionInvariant("ipv6_authority_not_supported", None),
            TransactionInvariant("not_found", None),
            PermissionDenied,
            TransactionInvariant("referenced", None),
            TransactionInvariant("unsupported_auth_type", None),
        ];
    ConnectionFinishAuthorization(CONNECTION_FINISH_AUTHORIZATION, ConnectionFinishAuthorizationRequest, ConnectionFinishAuthorizationResult):
        Control, "connection.finish_authorization", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("authorization_unknown", Some("This authorization is unknown, used or expired. Start the authorization again.")),
            TransactionInvariant("connection_changed", Some("The connection changed after this authorization started. Start the authorization again.")),
            TransactionInvariant("provider_refused", Some("The provider refused the authorization.")),
            TransactionInvariant("exchange_failed", Some("The authorization could not be completed. Start the authorization again.")),
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("invalid_input", None),
            CREDENTIAL_KEY_UNAVAILABLE,
            PermissionDenied,
        ];
    ConnectionTest(CONNECTION_TEST, ConnectionTestRequest, ConnectionTest):
        Control, "connection.test", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("connection_inactive", None),
            TransactionInvariant("invalid_input", None),
            PermissionDenied,
        ];
    ConnectionCopy(CONNECTION_COPY, ConnectionCopyRequest, ConnectionSummary):
        Control, "connection.copy", Command, "POST", ProjectAdmin,
        INTEGRATION_REFUSALS;
    ConnectionSetCredential(CONNECTION_SET_CREDENTIAL, ConnectionSetCredentialRequest, ConnectionSummary):
        Control, "connection.set_credential", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            CREDENTIAL_KEY_UNAVAILABLE,
            TransactionInvariant("deployment_in_progress", None),
            TransactionInvariant("immutable_field", None),
            TransactionInvariant("invalid_input", None),
            TransactionInvariant("ipv6_authority_not_supported", None),
            TransactionInvariant("not_found", None),
            PermissionDenied,
            TransactionInvariant("referenced", None),
            TransactionInvariant("unsupported_auth_type", None),
        ];
    ConnectionDeactivate(CONNECTION_DEACTIVATE, ConnectionAuthorizeRequest, ConnectionStatusResult):
        Control, "connection.deactivate", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("deployment_in_progress", None),
            TransactionInvariant("invalid_input", None),
            TransactionInvariant("not_found", None),
            PermissionDenied,
        ];
    ConnectionActivate(CONNECTION_ACTIVATE, ConnectionActivateRequest, ConnectionStatusResult):
        Control, "connection.activate", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            CREDENTIAL_KEY_UNAVAILABLE,
            TransactionInvariant("deployment_in_progress", None),
            TransactionInvariant("immutable_field", None),
            TransactionInvariant("invalid_input", None),
            TransactionInvariant("ipv6_authority_not_supported", None),
            TransactionInvariant("not_found", None),
            PermissionDenied,
        ];
    ConnectionList(CONNECTION_LIST, CaptureGapCloseRequest, ConnectionListResult):
        Control, "connection.list", Get, "GET", ProjectAdmin,
        INTEGRATION_REFUSALS;
    LogRead(LOG_READ, LogReadRequest, LogReadResult):
        Control, "log.read", Get, "GET", Granted,
        &[
            TransactionInvariant("invalid_input", None),
            TransactionInvariant("not_found", None),
            PermissionDenied,
        ];
    ConnectionEvents(CONNECTION_EVENTS, ConnectionEventsRequest, ConnectionEventsResult):
        Control, "connection.events", Get, "GET", ProjectAdmin,
        &[
            TransactionInvariant("invalid_input", None),
            TransactionInvariant("not_found", None),
            PermissionDenied,
        ];
    ConnectionGet(CONNECTION_GET, ConnectionAuthorizeRequest, ConnectionGetResult):
        Control, "connection.get", Get, "GET", ProjectAdmin,
        INTEGRATION_REFUSALS;
    PermissionMine(PERMISSION_MINE, Empty, PermissionMineResult):
        App, "permission.mine", Get, "GET", Member,
        PERMISSION_REFUSALS;
    UserRoleList(USER_ROLE_LIST, CaptureGapCloseRequest, UserRoleListResult):
        Control, "user_role.list", Get, "GET", ProjectAdmin,
        ROLE_LIST_REFUSALS;
    AppUserLookup(APP_USER_LOOKUP, Empty, AppUserLookupResult):
        App, "user.lookup", Get, "GET", Granted,
        PERMISSION_REFUSALS;
    RoleList(ROLE_LIST, CaptureGapCloseRequest, RoleListResult):
        Control, "role.list", Get, "GET", ProjectAdmin,
        ROLE_LIST_REFUSALS;
    RoleCreate(ROLE_CREATE, PermissionListRequest, RoleCreateResult):
        Control, "role.create", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(ROLE_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("admin_fixed", Some(ADMIN_FIXED_TEXT)),
            MalformedInput("invalid_input", Some("Use lowercase letters, digits and hyphens. Start with a letter or digit and use at most 64 bytes.")),
            PermissionDenied,
        ];
    RoleDeactivate(ROLE_DEACTIVATE, PermissionListRequest, RoleDeactivateResult):
        Control, "role.deactivate", Command, "POST", ProjectAdmin,
        ROLE_REFUSALS;
    RoleActivate(ROLE_ACTIVATE, PermissionListRequest, RoleActivateResult):
        Control, "role.activate", Command, "POST", ProjectAdmin,
        ROLE_REFUSALS;
    PermissionList(PERMISSION_LIST, PermissionListRequest, PermissionListResult):
        Control, "permission.list", Get, "GET", ProjectAdmin,
        &[
            TransactionInvariant("app_operations_unavailable", Some("The environment workloads or their app configurations could not be read.")),
            TransactionInvariant("app_write_incomplete", Some(ROLE_WRITE_INCOMPLETE_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("role_not_found", Some(ROLE_NOT_FOUND_TEXT)),
        ];
    PermissionGrant(PERMISSION_GRANT, PermissionGrantRequest, PermissionGrantResult):
        Control, "permission.grant", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(ROLE_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("admin_fixed", Some(ADMIN_FIXED_TEXT)),
            MalformedInput("invalid_input", None),
            TransactionInvariant(
                "operation_not_grantable",
                Some("This operation is fixed to admin or to every member, so no role takes it."),
            ),
            PermissionDenied,
            TransactionInvariant("role_not_found", Some(ROLE_MISSING_OR_INACTIVE_TEXT)),
        ];
    PermissionRevoke(PERMISSION_REVOKE, PermissionGrantRequest, PermissionRevokeResult):
        Control, "permission.revoke", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("admin_fixed", Some(ADMIN_FIXED_TEXT)),
            TransactionInvariant("app_write_incomplete", Some(ROLE_WRITE_INCOMPLETE_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant(
                "permission_not_held",
                Some("The role does not hold this operation."),
            ),
            TransactionInvariant("role_not_found", Some(ROLE_NOT_FOUND_TEXT)),
        ];
    UserRoleGrant(USER_ROLE_GRANT, UserRoleGrantRequest, UserRoleGrantResult):
        Control, "user_role.grant", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("admin_covered", Some(ADMIN_COVERED_TEXT)),
            TransactionInvariant("app_write_incomplete", Some(ROLE_WRITE_INCOMPLETE_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("role_not_found", Some(ROLE_MISSING_OR_INACTIVE_TEXT)),
            TransactionInvariant("user_not_found", Some(APP_USER_NOT_FOUND_TEXT)),
        ];
    UserRoleRevoke(USER_ROLE_REVOKE, UserRoleGrantRequest, UserRoleRevokeResult):
        Control, "user_role.revoke", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(ROLE_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant(
                "admin_covered",
                Some(
                    "The user holds project-admin or org-admin, so admin stays. Revoke that first.",
                ),
            ),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("user_not_found", Some(APP_USER_NOT_FOUND_TEXT)),
        ];
    NumberCounterSet(NUMBER_COUNTER_SET, NumberCounterSetRequest, NumberCounterSetResult):
        App, "number_counter.set", Command, "POST", Granted,
        &[
            TransactionInvariant(
                "counter_assigned_per_key",
                Some("A per= counter gives each key one number for good, so it is never set."),
            ),
            TransactionInvariant(
                "counter_not_found",
                Some("The pattern of the sequence has no counter of this name."),
            ),
            TransactionInvariant("idempotency_conflict", Some(SET_CONFLICT_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("sequence_not_found", Some(SEQUENCE_NOT_FOUND_TEXT)),
        ];
    NumberSequenceSet(NUMBER_SEQUENCE_SET, NumberSequenceSetRequest, NumberSequenceSetResult):
        App, "number_sequence.set", Command, "POST", Granted,
        &[
            TransactionInvariant("idempotency_conflict", Some(SET_CONFLICT_TEXT)),
            MalformedInput("invalid_input", None),
            TransactionInvariant(
                "pattern_counter_changed",
                Some("Keep the same reset or per option and key when you reuse a counter name."),
            ),
            TransactionInvariant(
                "pattern_fields_added",
                Some("The new pattern must use only fields in the current pattern."),
            ),
            TransactionInvariant(
                "pattern_requires_bare_counter",
                Some("This sequence requires one counter without options or other text."),
            ),
            PermissionDenied,
            TransactionInvariant("sequence_not_found", Some(SEQUENCE_NOT_FOUND_TEXT)),
        ];
    WorkflowAuthor(WORKFLOW_AUTHOR, WorkflowAuthorRequest, WorkflowAuthorResult):
        App, "workflow.author", Command, "POST", Admin,
        &[
            TransactionInvariant("apply_in_progress", None),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("workflow_path_taken", None),
            TransactionInvariant("workflow_version_exists", None),
        ];
    WorkflowEnable(WORKFLOW_ENABLE, WorkflowDisableRequest, WorkflowAuthorResult):
        App, "workflow.enable", Command, "POST", Admin,
        &[
            TransactionInvariant("apply_in_progress", None),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("workflow_path_taken", None),
            TransactionInvariant("workflow_version_not_found", None),
        ];
    WorkflowDisable(WORKFLOW_DISABLE, WorkflowDisableRequest, WorkflowAuthorResult):
        App, "workflow.disable", Command, "POST", Admin,
        &[
            TransactionInvariant("apply_in_progress", None),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("workflow_version_not_found", None),
        ];
    WorkflowList(WORKFLOW_LIST, Empty, WorkflowAuthorResult):
        App, "workflow.list", Get, "GET", Admin,
        LIST_REFUSALS;
    WorkflowRun(WORKFLOW_RUN, WorkflowRunRequest, WorkflowRunResult):
        App, "workflow.run", Command, "POST", Admin,
        &[
            TransactionInvariant("active_role_required", None),
            TransactionInvariant("idempotency_conflict", None),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("workflow_not_enabled", None),
        ];
    AppMine(APP_MINE, Empty, AppMineResult):
        Control, "app.mine", Get, "GET", Member,
        PERMISSION_REFUSALS;
    AppDefault(APP_DEFAULT, Option<AppChoice>, Empty):
        Control, "app.default", Command, "PUT", Member,
        &[
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("not_found", None),
        ];
    ControlMine(CONTROL_MINE, ControlMineRequest, ControlMineResult):
        Control, "control.mine", Get, "GET", Member,
        LIST_REFUSALS;
    UserList(USER_LIST, ControlMineRequest, UserListResult):
        Control, "user.list", Get, "GET", OrgOrProjectAdmin,
        LIST_REFUSALS;
    UserAccess(USER_ACCESS, UserAccessRequest, UserAccessResult):
        Control, "user.access", Get, "GET", OrgOrProjectAdmin,
        LIST_REFUSALS;
    UserCreate(USER_CREATE, UserCreateRequest, UserCreateResult):
        Control, "user.create", Command, "POST", OrgAdmin,
        &[
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("user_in_another_org", Some(USER_IN_ANOTHER_ORG_TEXT)),
            TransactionInvariant("user_refused", Some(USER_REFUSED_TEXT)),
        ];
    UserInvite(USER_INVITE, UserInviteRequest, UserInviteResult):
        Control, "user.invite", Command, "POST", OrgAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("env_not_found", Some(ENV_NOT_FOUND_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("project_not_found", Some(PROJECT_NOT_FOUND_TEXT)),
            TransactionInvariant("user_in_another_org", Some(USER_IN_ANOTHER_ORG_TEXT)),
            TransactionInvariant("user_not_found", Some(ORG_USER_NOT_FOUND_TEXT)),
            TransactionInvariant("user_refused", Some(USER_REFUSED_TEXT)),
        ];
    UserActivate(USER_ACTIVATE, OrgAdminGrantRequest, UserActivateResult):
        Control, "user.activate", Command, "POST", OrgAdmin,
        &[
            TransactionInvariant("user_write_incomplete", Some(USER_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("user_in_another_org", Some(USER_IN_ANOTHER_ORG_TEXT)),
            TransactionInvariant("user_not_found", Some(ORG_USER_NOT_FOUND_TEXT)),
        ];
    UserDeactivate(USER_DEACTIVATE, OrgAdminGrantRequest, UserActivateResult):
        Control, "user.deactivate", Command, "POST", OrgAdmin,
        &[
            TransactionInvariant("user_write_incomplete", Some(USER_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("user_not_found", Some(ORG_USER_NOT_FOUND_TEXT)),
        ];
    ProjectList(PROJECT_LIST, ControlMineRequest, ProjectListResult):
        Control, "project.list", Get, "GET", OrgAdmin,
        LIST_REFUSALS;
    OrgAdminGrant(ORG_ADMIN_GRANT, OrgAdminGrantRequest, OrgAdminGrantResult):
        Control, "org_admin.grant", Command, "POST", OrgAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("user_not_active", Some(USER_NOT_ACTIVE_TEXT)),
            TransactionInvariant("user_not_found", Some(ORG_USER_NOT_FOUND_TEXT)),
        ];
    OrgAdminRevoke(ORG_ADMIN_REVOKE, OrgAdminGrantRequest, OrgAdminGrantResult):
        Control, "org_admin.revoke", Command, "POST", OrgAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
        ];
    EnvList(ENV_LIST, EnvListRequest, EnvListResult):
        Control, "env.list", Get, "GET", AnyEnvAdmin,
        LIST_REFUSALS;
    EnvStatus(ENV_STATUS, EnvRequest, EnvStatusResult):
        Control, "env.status", Get, "GET", ProjectAdmin,
        &[
            TransactionInvariant("env_not_found", Some(ENV_NOT_FOUND_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
        ];
    MemberList(MEMBER_LIST, MemberListRequest, MemberListResult):
        Control, "member.list", Get, "GET", AnyEnvAdmin,
        LIST_REFUSALS;
    MemberGrant(MEMBER_GRANT, MemberGrantRequest, MemberGrantResult):
        Control, "member.grant", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("env_not_found", Some(ENV_NOT_FOUND_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("user_not_active", Some(USER_NOT_ACTIVE_TEXT)),
            TransactionInvariant("user_not_found", Some(ORG_USER_NOT_FOUND_TEXT)),
        ];
    MemberRevoke(MEMBER_REVOKE, MemberGrantRequest, MemberGrantResult):
        Control, "member.revoke", Command, "POST", ProjectAdmin,
        MEMBER_REVOKE_REFUSALS;
    ProjectAdminGrant(PROJECT_ADMIN_GRANT, ProjectAdminGrantRequest, ProjectAdminGrantResult):
        Control, "project_admin.grant", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("env_not_found", Some(ENV_NOT_FOUND_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant("project_not_found", Some(PROJECT_NOT_FOUND_TEXT)),
            TransactionInvariant("user_not_active", Some(USER_NOT_ACTIVE_TEXT)),
            TransactionInvariant("user_not_found", Some(ORG_USER_NOT_FOUND_TEXT)),
        ];
    ProjectAdminRevoke(PROJECT_ADMIN_REVOKE, ProjectAdminGrantRequest, ProjectAdminGrantResult):
        Control, "project_admin.revoke", Command, "POST", ProjectAdmin,
        &[
            TransactionInvariant("admin_covered", Some(ADMIN_COVERED_TEXT)),
            TransactionInvariant("app_write_incomplete", Some(APP_WRITE_INCOMPLETE_TEXT)),
            TransactionInvariant("env_not_found", Some(ENV_NOT_FOUND_TEXT)),
            MalformedInput("invalid_input", None),
            PermissionDenied,
        ];
    EnvActivate(ENV_ACTIVATE, EnvRequest, EnvStatus):
        Control, "env.activate", Command, "POST", OrgAdmin,
        ENV_ACTIVATION_REFUSALS;
    EnvDeactivate(ENV_DEACTIVATE, EnvRequest, EnvStatus):
        Control, "env.deactivate", Command, "POST", OrgAdmin,
        ENV_ACTIVATION_REFUSALS;
    ProjectActivate(PROJECT_ACTIVATE, ProjectRequest, ProjectStatus):
        Control, "project.activate", Command, "POST", OrgAdmin,
        PROJECT_ACTIVATION_REFUSALS;
    ProjectDeactivate(PROJECT_DEACTIVATE, ProjectRequest, ProjectStatus):
        Control, "project.deactivate", Command, "POST", OrgAdmin,
        PROJECT_ACTIVATION_REFUSALS;
    ProjectCreate(PROJECT_CREATE, ProjectCreateRequest, ProjectCreated):
        Control, "project.create", Command, "POST", OrgAdmin,
        &[
            MalformedInput("invalid_input", None),
            PermissionDenied,
            TransactionInvariant(
                "project_exists",
                Some("This project is a project of the org already."),
            ),
        ];
}

/// One host route as an attachment of the route table.
#[derive(Debug)]
pub struct HostAttachment {
    pub route: &'static HostRoute,
    /// The sealed operation id, such as `wamn-control:permission/mine@0.10.0`.
    /// A host-run write stamps it.
    pub operation: wamn_package::registered_operation::RegisteredOperation,
    /// The operation id without its version, as a stored permission names it.
    pub reference: String,
    path: Option<String>,
    pub auth_policy: AttachmentAuthPolicy,
}

impl HostAttachment {
    /// The path of the JSON endpoint, if the operation has one.
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// The HTTP method accepted at the native ingress.
    pub fn method(&self) -> &'static str {
        self.route.method
    }

    /// Ingress checks application operations. Control authorizes its own
    /// routes after reading the request scope.
    pub fn registered_operation(
        &self,
    ) -> Option<&wamn_package::registered_operation::RegisteredOperation> {
        if self.route.operation.set() == HostRouteSet::Control {
            return None;
        }
        matches!(
            self.route.authority,
            HostRouteAuthority::Admin | HostRouteAuthority::Granted
        )
        .then_some(&self.operation)
    }
}

/// Every host route by its set and attachment id. The two sets are served
/// under different audiences, so a route of each set can derive one id, as
/// `user.list` does.
static ATTACHMENTS: LazyLock<BTreeMap<HostRouteSet, BTreeMap<CanonicalName, HostAttachment>>> =
    LazyLock::new(|| {
        let mut sets = BTreeMap::<_, BTreeMap<_, _>>::new();
        let path_prefix = PATH_PREFIX.trim_end_matches('/');
        for route in ROUTES {
            let (model, action) = route
                .operation
                .name()
                .split_once('.')
                .expect("a host route names its model and action");
            let id = route_attachment_id(PACKAGE_WIT_NAME.as_str(), model, action);
            let operation = operation_token_from_wit_name(
                PACKAGE_WIT_NAME.as_str(),
                host_route_version(),
                &route
                    .operation
                    .name()
                    .parse()
                    .expect("fixed local host operation"),
            )
            .expect("fixed registered host operation");
            let auth_policy = match route.operation.set() {
                HostRouteSet::App => AttachmentAuthPolicy::PatAndSession,
                // A control audience is for browser sessions only.
                HostRouteSet::Control => AttachmentAuthPolicy::Session,
            };
            let attachment = HostAttachment {
                route,
                reference: sealed_operation_reference(operation.as_str()).to_owned(),
                operation,
                path: (!route.is_native_only()).then(|| route_path(path_prefix, model, action)),
                auth_policy,
            };
            let set = route.operation.set();
            let attachments = sets.entry(set).or_default();
            assert!(
                attachments.insert(id, attachment).is_none(),
                "duplicate {set:?} attachment for {}",
                route.operation.name()
            );
        }
        sets
    });

impl HostRouteSet {
    /// Generate the native contracts of the routes in this set.
    pub fn openapi(self) -> Value {
        let refusals = schema::<DeclaredRefusal>();
        let refusal_shapes: BTreeMap<_, _> = refusals["oneOf"]
            .as_array()
            .expect("declared refusals are variants")
            .iter()
            .map(|shape| {
                let code = shape["properties"]["code"]["enum"][0]
                    .as_str()
                    .expect("declared refusal has a code");
                (code, shape)
            })
            .collect();
        let paths = self.attachments().filter_map(|(_, attachment)| {
            let route = attachment.route;
            let schemas = route.schemas?;
            let path = attachment.path().expect("JSON route path");
            let method = attachment.method().to_ascii_lowercase();
            let read = attachment.method() == "GET";
            let (input, output) = schemas();
            let mut errors = Vec::new();
            let variants = route.refusals.iter().map(|refusal| {
                let (code, text, source) = refusal.parts();
                let mut shape = refusal_shapes[code].clone();
                let required = shape["properties"]["detail"]["required"]
                    .as_array().map_or(&[][..], Vec::as_slice);
                errors.push(json!({"literal": code, "required": required, "sources": [source], "text": text}));
                shape["properties"]["code"] = json!({"const": code});
                shape["additionalProperties"] = json!(false);
                shape
            }).collect::<Vec<_>>();
            let outcome = |member, value| wire_item(member, value, !read);
            let mut operation = json!({
                "operationId": attachment.operation.as_str(),
                "responses": {"200": {
                    "description": "Operation outcomes",
                    "content": media_type(wire_array(json!({"oneOf": [
                        outcome("value", output), outcome("error", json!({"oneOf": variants}))
                    ]})))
                }},
                "x-wamn-contract": {"authority": route.authority, "errors": errors}
            });
            if read {
                let properties = input["properties"].as_object().into_iter().flatten();
                let required = input["required"].as_array().map_or(&[][..], Vec::as_slice);
                let parameters: Vec<_> = properties.map(|(name, value)| json!({
                    "in": "query", "name": name,
                    "required": required.iter().any(|key| key == name.as_str()),
                    "content": media_type(value)
                })).collect();
                if !parameters.is_empty() {
                    operation["parameters"] = json!(parameters);
                }
            } else {
                operation["requestBody"] = json!({
                    "required": true, "content": media_type(wire_array(wire_item("value", input, true)))
                });
            }
            Some((path, json!({(method): operation})))
        }).collect::<BTreeMap<_, _>>();
        let mut document = json!({"openapi": "3.1.0", "info": {"title": PACKAGE, "version": VERSION}, "paths": paths});
        if self == Self::Control {
            document["components"] = json!({"schemas": env_file_components()});
        }
        document
    }

    /// Every route of this set, by attachment id.
    pub fn attachments(
        self,
    ) -> impl Iterator<Item = (&'static CanonicalName, &'static HostAttachment)> {
        ATTACHMENTS.get(&self).into_iter().flatten()
    }

    /// One route of this set by attachment id.
    pub fn attachment(self, id: &CanonicalName) -> Option<&'static HostAttachment> {
        ATTACHMENTS.get(&self)?.get(id)
    }

    /// One JSON route of this set by its HTTP path.
    pub fn by_path(self, path: &str) -> Option<(&'static CanonicalName, &'static HostAttachment)> {
        type Paths = BTreeMap<&'static str, (&'static CanonicalName, &'static HostAttachment)>;
        static BY_PATH: LazyLock<BTreeMap<HostRouteSet, Paths>> = LazyLock::new(|| {
            ATTACHMENTS
                .iter()
                .map(|(&set, attachments)| {
                    let paths = attachments
                        .iter()
                        .filter_map(|(id, attachment)| {
                            let path = attachment.path()?;
                            Some((path, (id, attachment)))
                        })
                        .collect();
                    (set, paths)
                })
                .collect()
        });
        BY_PATH.get(&self)?.get(path).copied()
    }
}

fn media_type(schema: impl Serialize) -> Value {
    json!({"application/json": {"schema": schema}})
}

fn wire_array(items: Value) -> Value {
    let mut schema = json!({"type": "array", "minItems": 1, "maxItems": 1});
    schema["items"] = items;
    schema
}

fn wire_item(member: &str, value: Value, keyed: bool) -> Value {
    let mut item = json!({"type": "object", "properties": {}, "required": [member], "additionalProperties": false});
    item["properties"][member] = value;
    if keyed {
        item["properties"]["request_id"] = json!({"type": "string"});
        item["required"]
            .as_array_mut()
            .expect("required list")
            .push(json!("request_id"));
    }
    item
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_operations::NUMBER_SEQUENCE_SET;

    #[test]
    fn finish_authorization_omits_absent_members_and_rejects_null() -> serde_json::Result<()> {
        let route = host_operations::CONNECTION_FINISH_AUTHORIZATION;
        for (present, absent) in [("code", "error"), ("error", "code")] {
            let mut input = json!({"state": "", (present): ""});
            let request = route.parse(&input)?;
            assert!(serde_json::to_value(request)?.get(absent).is_none());
            input[absent] = Value::Null;
            assert!(route.parse(&input).is_err());
        }
        Ok(())
    }

    #[test]
    fn device_apps_default_to_empty_and_use_application_names() -> serde_json::Result<()> {
        let mut input = json!({"project":"alpha","env":"dev","name":"1printer",
            "roles":["reader"],"display_name":"Printer","lifetime_seconds":3600,"public_key":""});
        let route = host_operations::EDGE_DEVICE_CREATE;
        assert!(route.parse(&input)?.allowed_apps.is_empty());
        input["allowed_apps"] = json!(["shop", "order-entry"]);
        let request = route.parse(&input)?;
        assert_eq!(
            serde_json::to_value(request.allowed_apps)?,
            input["allowed_apps"]
        );
        input["allowed_apps"] = json!(["invalid--name"]);
        assert!(route.parse(&input).is_err());
        Ok(())
    }

    #[test]
    fn log_read_is_granted_in_the_requested_environment() {
        let (_, route) = HostRouteSet::Control
            .attachments()
            .find(|(_, item)| item.route.operation == HostOperation::LogRead)
            .expect("log.read is a control route");
        assert_eq!(route.route.authority, HostRouteAuthority::Granted);
        assert!(is_granted_host_route_operation(&route.reference));
        assert!(route.registered_operation().is_none());
    }

    #[test]
    fn number_sequence_set_is_a_granted_app_command() {
        let (_, attachment) = HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == HostOperation::NumberSequenceSet)
            .expect("the application serves the number sequence set route");
        assert_eq!(attachment.route.type_, OperationType::Command);
        assert_eq!(attachment.route.authority, HostRouteAuthority::Granted);
        assert_eq!(attachment.method(), "POST");

        let request = NUMBER_SEQUENCE_SET.parse(json!({
            "app": "receiving", "sequence": "purchase_order", "pattern": "PO-2/{seq:po}",
        }))
        .expect("the route accepts the number sequence set request");
        assert_eq!(request.app.as_str(), "receiving");
        assert_eq!(request.sequence, "purchase_order");
        assert_eq!(
            NUMBER_SEQUENCE_SET
                .answer(NumberSequenceSetResult { pattern: request.pattern })
                .expect("the route encodes the stored pattern"),
            json!({"pattern": "PO-2/{seq:po}"}),
        );
    }

    #[test]
    fn file_lookup_accepts_only_the_published_id_range() {
        let (_, route) = HostRouteSet::App
            .attachments()
            .find(|(_, route)| route.route.operation == HostOperation::FileLookup)
            .expect("file lookup attachment");
        let openapi = HostRouteSet::App.openapi();
        let ids = &openapi["paths"][route.path().expect("file lookup path")]["get"]["parameters"]
            [0]["content"]["application/json"]["schema"];
        assert_eq!(ids["minItems"], 1);
        assert_eq!(ids["maxItems"], 100);
        let min = 1;
        let max = usize::try_from(ids["maxItems"].as_u64().expect("maximum ID count"))
            .expect("maximum ID count fits in usize");
        for (count, accepted) in [(min - 1, false), (min, true), (max, true), (max + 1, false)] {
            let ids = vec![uuid::Uuid::nil(); count];
            assert_eq!(
                host_operations::FILE_LOOKUP
                    .parse(json!({ "ids": ids }))
                    .is_ok(),
                accepted
            );
        }
        assert!(
            host_operations::FILE_LOOKUP
                .parse(json!({"ids": ["not-a-uuid"]}))
                .is_err()
        );
    }

    #[test]
    fn openapi_generates_for_each_host_route_set() {
        let sets: std::collections::BTreeSet<_> =
            ROUTES.iter().map(|route| route.operation.set()).collect();
        for set in sets {
            let document = set.openapi();
            assert!(
                document["paths"]
                    .as_object()
                    .is_some_and(|paths| !paths.is_empty())
            );
        }
    }

    #[test]
    fn environment_document_uses_one_resolvable_schema() {
        let document = HostRouteSet::Control.openapi();
        let request = &document["paths"]["/wamn_control/env/configure"]["post"]["requestBody"]
            ["content"]["application/json"]["schema"]["items"]["properties"]["value"]
            ["properties"]["document"];
        let result = &document["paths"]["/wamn_control/env/document"]["get"]["responses"]["200"]
            ["content"]["application/json"]["schema"]["items"]["oneOf"][0]["properties"]["value"];
        assert_eq!(request, result);
        assert!(result["$ref"].is_string());

        fn resolve_references(root: &Value, value: &Value) {
            match value {
                Value::Object(object) => {
                    if let Some(reference) = object.get("$ref") {
                        let pointer = reference.as_str().unwrap().strip_prefix('#').unwrap();
                        assert!(root.pointer(pointer).is_some(), "unresolved reference {reference}");
                    }
                    object.values().for_each(|child| resolve_references(root, child));
                }
                Value::Array(items) => items.iter().for_each(|child| resolve_references(root, child)),
                _ => {}
            }
        }
        resolve_references(&document, &document);
    }
}
