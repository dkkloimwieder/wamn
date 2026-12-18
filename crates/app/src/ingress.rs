//! Caller grants and route authentication contracts.

use std::collections::HashSet;
use std::sync::Arc;

use wamn_package::AttachmentAuthPolicy;

/// A header from the original route request.
#[derive(Clone)]
pub struct Header {
    pub name: String,
    pub value: String,
}

impl std::fmt::Debug for Header {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Header")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The HTTP status and code for a refused request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthRejection {
    pub status: u16,
    pub code: String,
}

impl std::fmt::Display for AuthRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "authentication refused (HTTP {}): {}",
            self.status, self.code
        )
    }
}

impl std::error::Error for AuthRejection {}

const UNAUTHORIZED_STATUS: u16 = 401;
const UNAUTHORIZED_CODE: &str = "unauthorized";
const AUTHENTICATION_UNAVAILABLE_STATUS: u16 = 503;
const AUTHENTICATION_UNAVAILABLE_CODE: &str = "authentication-unavailable";
/// 503, because the environment exists and serves again once it is active
/// (docs/architecture/execution.md#routing-and-availability).
const ENV_INACTIVE_STATUS: u16 = 503;
const ENV_INACTIVE_CODE: &str = "env-inactive";

/// Host-owned record of an originating caller and its operation grants.
///
/// The grants are the stored application authority of the caller: whether it
/// holds `admin`, and the distinct stable operation references
/// (`<package>:<interface>/<operation>`) its other roles hold
/// (docs/architecture/execution.md#routing-and-availability).
///
/// The guest can hold only the resource handle. It cannot construct this value,
/// inspect the grant set, or replace the principal while forwarding it to router
/// delivery.
#[derive(Clone)]
pub struct AuthenticatedCaller {
    attachment_id: wamn_package::canonical_name::CanonicalName,
    principal_id: wamn_identity_protocol::PrincipalId,
    credential_type: CredentialType,
    admin: bool,
    permissions: Arc<HashSet<String>>,
    active_role: Option<Box<str>>,
}

/// The credential that authenticated the original request, owned by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialType {
    /// A freshly authenticated platform access token.
    Pat,
    /// Verified bearer identity with project database grants.
    Session,
    /// A service identity pinned by trusted queue admission.
    QueuedService,
    /// A signature verified with an enabled external connection credential.
    Connection,
}

impl std::fmt::Debug for AuthenticatedCaller {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AuthenticatedCaller")
            .field("attachment_id", &self.attachment_id)
            .field("principal_id", &self.principal_id)
            .field("credential_type", &self.credential_type)
            .field("admin", &self.admin)
            .field("active_role", &self.active_role)
            .field("permission_count", &self.permissions.len())
            .finish_non_exhaustive()
    }
}

impl AuthenticatedCaller {
    /// Record the caller that a host authenticated for one attachment.
    ///
    /// `admin` is whether the caller currently holds the built-in `admin` role.
    /// `permissions` are the stable operation references of its other roles.
    /// `active_role` is the one role the caller acts with, when it has one
    /// (docs/architecture/execution.md#environment-workflows).
    pub fn new(
        attachment_id: wamn_package::canonical_name::CanonicalName,
        principal_id: wamn_identity_protocol::PrincipalId,
        credential_type: CredentialType,
        admin: bool,
        permissions: HashSet<String>,
        active_role: Option<Box<str>>,
    ) -> Self {
        Self {
            attachment_id,
            principal_id,
            credential_type,
            admin,
            permissions: Arc::new(permissions),
            active_role,
        }
    }

    /// Return the immutable attachment identity whose policy produced this caller record.
    pub fn attachment_id(&self) -> &wamn_package::canonical_name::CanonicalName {
        &self.attachment_id
    }

    /// Return the opaque platform principal used by router traces and refusals.
    pub fn principal_id(&self) -> &wamn_identity_protocol::PrincipalId {
        &self.principal_id
    }

    /// Return the original credential type, unchanged across nested calls.
    pub fn credential_type(&self) -> CredentialType {
        self.credential_type
    }

    /// Whether the caller holds the built-in `admin` role.
    pub fn admin(&self) -> bool {
        self.admin
    }

    /// The one role the caller acts with: `admin` for an admin, the single
    /// role of a caller that holds exactly one, the run's role for a queued
    /// run, and none otherwise.
    pub fn active_role(&self) -> Option<&str> {
        self.active_role.as_deref()
    }

    /// Make sure of one sealed registered-operation token of the serving release.
    ///
    /// `admin` holds every operation the release serves. Any other caller holds
    /// the operation when it holds the token's stable reference, the token
    /// without its `@<version>`. The caller asks only about tokens of the
    /// serving release, so a stored reference the release does not serve grants
    /// nothing. A host route is not grantable, so a stored row that names one
    /// grants nothing either (docs/architecture/execution.md#host-run-routes),
    /// except a granted host route such as `number_counter.set`
    /// (docs/architecture/data-access.md#setting-a-counter).
    pub fn permits(&self, operation: &str) -> bool {
        permits(self.admin, operation, |reference| {
            self.permissions.contains(reference)
        })
    }
}

/// Check a sealed operation against the active roles of one project environment.
pub fn permits(admin: bool, operation: &str, holds: impl FnOnce(&str) -> bool) -> bool {
    admin
        || ((!wamn_routes::is_host_route_operation(operation)
            || wamn_routes::is_granted_host_route_operation(operation))
            && holds(wamn_package::sealed_operation_reference(operation)))
}

/// Authentication facts resolved by the host for one route.
#[derive(Debug, Clone, Copy)]
pub struct RoutePolicy<'a> {
    pub policy: &'a AttachmentAuthPolicy,
}

/// The host's route definitions and policies from workload configuration or an edge bundle.
pub trait RouteProvider: Send + Sync + std::fmt::Debug {
    fn lookup(
        &self,
        method: &str,
        path: &str,
    ) -> Option<&wamn_routes::http_route_data::RouteDefinition>;
    /// The HTTP definition bound to this attachment.
    fn definition(
        &self,
        id: &wamn_package::canonical_name::CanonicalName,
    ) -> Option<&wamn_routes::http_route_data::RouteDefinition>;

    fn target(&self) -> &wamn_registry::ProjectEnvKey;
    fn route(&self, id: &wamn_package::canonical_name::CanonicalName) -> Option<RoutePolicy<'_>>;
}

/// Facts learned while authenticating a signed route, including refused requests.
#[derive(Debug, Default)]
pub struct SignatureObservation {
    /// The internal cause of a refusal, omitted from the HTTP response.
    pub failure: Option<SignatureFailure>,
    /// Set as soon as the credential name resolves in the environment.
    pub connection_id: Option<uuid::Uuid>,
    /// Remains `None` until authentication reads the connection.
    pub connection: Option<SignedConnection>,
}

/// The integration and logging settings read from the signing connection.
#[derive(Debug)]
pub struct SignedConnection {
    pub credential_header: CredentialHeader,
    pub integration_type: wamn_registry::integration_code::IntegrationCode,
    pub log_level: wamn_log_event::Severity,
    pub log_payload: bool,
}

/// The connection's HTTP credential header, independent of the route signature header.
#[derive(Debug, PartialEq, Eq)]
pub enum CredentialHeader {
    Named(Box<str>),
    None,
    Unreadable,
}

/// Why the host refused admission or authentication for a signed route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureFailure {
    MissingSignature,
    InvalidSignature,
    UnboundConnection,
    InactiveConnection,
    UnreadableSecret,
    ConnectionUnavailable,
    CallerRefused,
    EnvironmentInactive,
    AdmissionUnavailable,
}

/// The host's mechanism for route admission and credential checks.
///
/// [`authenticate_policy`] checks admission before it applies the route policy.
/// It admits a `none` policy itself. For other policies, the authenticator reads the
/// credential and returns an optional caller with its operation grants, or an HTTP refusal.
#[async_trait::async_trait]
pub trait RouteAuthenticator: Send + Sync + std::fmt::Debug {
    /// Return whether the target project and environment are inactive.
    async fn inactive(&self, target: &wamn_registry::ProjectEnvKey) -> anyhow::Result<bool>;

    /// Authenticate one request to a route whose policy is not `none`.
    async fn authenticate(
        &self,
        request: AuthenticationRequest<'_>,
        observed: &mut SignatureObservation,
    ) -> Result<Option<AuthenticatedCaller>, AuthRejection>;
}

/// One request to a protected route, as the route plugin resolved it.
#[derive(Clone, Copy)]
pub struct AuthenticationRequest<'a> {
    /// The project and environment of the host that serves the route.
    pub target: &'a wamn_registry::ProjectEnvKey,
    pub attachment_id: &'a wamn_package::canonical_name::CanonicalName,
    /// The attachment's parsed policy. It is never `none`.
    pub policy: &'a AttachmentAuthPolicy,
    pub headers: &'a [Header],
    /// Exact request bytes, before JSON decoding or route mapping.
    pub body: &'a [u8],
}

/// Hand-written so a debug print never shows a header, because the headers
/// carry the credential.
impl std::fmt::Debug for AuthenticationRequest<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AuthenticationRequest")
            .field("attachment_id", &self.attachment_id)
            .field("policy", &self.policy)
            .field("header_count", &self.headers.len())
            .finish_non_exhaustive()
    }
}

/// Apply a host-resolved policy, including a fixed native host route.
pub async fn authenticate_policy(
    authenticator: Option<&dyn RouteAuthenticator>,
    target: &wamn_registry::ProjectEnvKey,
    attachment_id: &wamn_package::canonical_name::CanonicalName,
    route: RoutePolicy<'_>,
    headers: &[Header],
    body: &[u8],
    observed: &mut SignatureObservation,
) -> Result<Option<AuthenticatedCaller>, AuthRejection> {
    let signed = matches!(route.policy, AttachmentAuthPolicy::Signature { .. });
    if let Some(authenticator) = authenticator {
        let inactive = authenticator.inactive(target).await.map_err(|error| {
            if signed {
                observed.failure = Some(SignatureFailure::AdmissionUnavailable);
            }
            tracing::warn!(error = %error, "host admission status unavailable");
            authentication_unavailable()
        })?;
        if inactive {
            if signed {
                observed.failure = Some(SignatureFailure::EnvironmentInactive);
            }
            return Err(AuthRejection {
                status: ENV_INACTIVE_STATUS,
                code: ENV_INACTIVE_CODE.to_owned(),
            });
        }
    }
    let policy = route.policy;
    if *policy == AttachmentAuthPolicy::None {
        return Ok(None);
    }
    let authenticator = authenticator.ok_or_else(|| {
        if signed {
            observed.failure = Some(SignatureFailure::AdmissionUnavailable);
            signature_unauthorized()
        } else {
            authentication_unavailable()
        }
    })?;
    authenticator
        .authenticate(
            AuthenticationRequest {
                target,
                attachment_id,
                policy,
                headers,
                body,
            },
            observed,
        )
        .await
}

/// The refusal for a missing, malformed or rejected credential.
pub fn unauthorized() -> AuthRejection {
    AuthRejection {
        status: UNAUTHORIZED_STATUS,
        code: UNAUTHORIZED_CODE.to_string(),
    }
}

/// Refuse a signature without exposing any detail in the HTTP body.
pub fn signature_unauthorized() -> AuthRejection {
    AuthRejection {
        status: UNAUTHORIZED_STATUS,
        code: String::new(),
    }
}

/// The refusal for a credential mechanism that cannot answer now.
pub fn authentication_unavailable() -> AuthRejection {
    AuthRejection {
        status: AUTHENTICATION_UNAVAILABLE_STATUS,
        code: AUTHENTICATION_UNAVAILABLE_CODE.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn originating_caller_holds_its_references_or_admin() {
        let caller = AuthenticatedCaller {
            attachment_id: "widget-http".parse().unwrap(),
            principal_id: "11111111-1111-4111-8111-111111111111".parse().unwrap(),
            credential_type: CredentialType::Pat,
            admin: false,
            permissions: Arc::new(HashSet::from(["platform-fixture:widget/get".to_string()])),
            active_role: None,
        };
        assert_eq!(caller.attachment_id(), "widget-http");
        assert_eq!(
            caller.principal_id(),
            &"11111111-1111-4111-8111-111111111111"
                .parse::<wamn_identity_protocol::PrincipalId>()
                .unwrap()
        );
        // A stored reference holds the operation at any served version.
        assert!(caller.permits("platform-fixture:widget/get@1.0.0"));
        assert!(caller.permits("platform-fixture:widget/get@2.1.0"));
        assert!(!caller.permits("platform-fixture:widget/query@1.0.0"));
        assert!(!caller.permits("platform-fixture:widget-maker/get@1.0.0"));
        assert!(!caller.permits("widget.get"));
        let admin = AuthenticatedCaller {
            admin: true,
            permissions: Arc::new(HashSet::new()),
            ..caller.clone()
        };
        assert!(admin.permits("platform-fixture:widget/query@1.0.0"));
        assert!(admin.permits("wamn-control:role/create@0.10.0"));
        // A stored row that names a host route admits no caller but admin.
        let stored = AuthenticatedCaller {
            permissions: Arc::new(HashSet::from(["wamn-control:role/create".to_string()])),
            ..caller.clone()
        };
        assert!(!stored.permits("wamn-control:role/create@0.10.0"));
        assert_eq!(
            wamn_package::sealed_operation_reference("platform-fixture:widget/get@1.0.0"),
            "platform-fixture:widget/get"
        );
        assert_eq!(caller.credential_type(), CredentialType::Pat);
    }
}
