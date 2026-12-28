//! Platform route admission and authentication.
//!
//! The route plugin calls [`PlatformRouteAuthenticator`] to check admission.
//! For a policy that names a credential, it calls the authenticator again.
//! The authenticator verifies a PAT through its project database.
//! It verifies an access token through the configured issuer.
//! It reads authorization from the project database. Signature policies verify the
//! raw body with the bound connection credential and return its active principal.

use std::collections::HashSet;
use std::sync::Arc;
use wamn_package::AttachmentAuthPolicy;

use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;
use tracing::Instrument as _;
use wamn_app::ingress::{
    AuthRejection, AuthenticatedCaller, AuthenticationRequest, CredentialHeader, CredentialType,
    Header, RouteAuthenticator, SignatureFailure, SignatureObservation, SignedConnection,
    authentication_unavailable, signature_unauthorized, unauthorized,
};
use wamn_identity_protocol::PAT_TOKEN_PREFIX;
use wamn_identity_protocol::secret::PatToken;

use crate::access_token::AccessTokenVerifier;
use crate::authorization::{Authorization, held_grants};
use wamn_connection::connection_credentials::MissingCredential;
use wamn_connection::connection_facts::{ConnectionDefinition, ConnectionFacts};
use wamn_connection::connection_memory::ConnectionStatus;
use wamn_connection_type::http_auth::{AuthType, HmacCredential};

fn refuse(observed: &mut SignatureObservation, failure: SignatureFailure) -> AuthRejection {
    observed.failure = Some(failure);
    signature_unauthorized()
}

fn signature_read_error(error: &anyhow::Error) -> AuthRejection {
    if error
        .chain()
        .any(<dyn std::error::Error>::is::<MissingCredential>)
    {
        return signature_unauthorized();
    }
    tracing::warn!("signature authentication read or decryption failed");
    authentication_unavailable()
}

/// The host's admission and authentication authority for application routes.
#[derive(Debug)]
pub struct PlatformRouteAuthenticator {
    postgres: Arc<Authorization>,
    verifier: Option<AccessTokenVerifier>,
}

impl PlatformRouteAuthenticator {
    /// Bind a host to its authorization store and configured issuer.
    pub fn new(postgres: Arc<Authorization>, verifier: Option<AccessTokenVerifier>) -> Self {
        Self { postgres, verifier }
    }

    fn connection_facts(
        &self,
        project: &wamn_registry::ProjectEnvKey,
    ) -> Result<Arc<ConnectionFacts>, AuthRejection> {
        Arc::clone(&self.postgres)
            .project_facts(project)
            .map_err(|_| authentication_unavailable())
    }

    async fn authenticate_signature(
        &self,
        facts: &ConnectionFacts,
        header: &str,
        credential: &str,
        headers: &[Header],
        body: &[u8],
        observed: &mut SignatureObservation,
    ) -> Result<wamn_identity_protocol::PrincipalId, AuthRejection> {
        use SignatureFailure::{
            ConnectionUnavailable, InactiveConnection, InvalidSignature, MissingSignature,
            UnboundConnection, UnreadableSecret,
        };
        let mut values = headers
            .iter()
            .filter(|value| value.name.eq_ignore_ascii_case(header));
        let value = values
            .next()
            .ok_or_else(|| refuse(observed, MissingSignature))?;
        if values.next().is_some() {
            return Err(refuse(observed, InvalidSignature));
        }
        let signature = value
            .value
            .strip_prefix("sha256=")
            .ok_or_else(|| refuse(observed, InvalidSignature))?;
        let signature = format!("sha256:{signature}")
            .parse::<wamn_digest::Digest>()
            .map_err(|_| refuse(observed, InvalidSignature))?;
        let name = facts
            .reader()
            .connection_name(credential)
            .map_err(|_| refuse(observed, UnboundConnection))?;
        let connections = facts.env_connections().await.map_err(|error| {
            observed.failure = Some(ConnectionUnavailable);
            signature_read_error(&error)
        })?;
        let connection = connections
            .connections
            .get(name)
            .ok_or_else(|| refuse(observed, UnboundConnection))?;
        observed.connection_id = Some(*connection);
        let answer = facts
            .answer(connection)
            .await
            .map_err(|error| {
                observed.failure = Some(ConnectionUnavailable);
                signature_read_error(&error)
            })?
            .ok_or_else(|| refuse(observed, ConnectionUnavailable))?;
        let fact = &answer.fact;
        observed.connection = Some(SignedConnection {
            credential_header: match answer.credential_header() {
                Ok(Some(name)) => CredentialHeader::Named(name.into()),
                Ok(None) => CredentialHeader::None,
                Err(_) => CredentialHeader::Unreadable,
            },
            integration_type: answer.generation.integration_type.clone(),
            log_level: fact.log_level,
            log_payload: fact.log_payload,
        });
        if fact.status != ConnectionStatus::Active {
            return Err(refuse(observed, InactiveConnection));
        }
        let ConnectionDefinition::Http {
            auth: Ok(AuthType::Hmac { header: configured }),
            ..
        } = &answer.definition
        else {
            return Err(refuse(observed, UnreadableSecret));
        };
        if !configured
            .as_header_name()
            .as_str()
            .eq_ignore_ascii_case(header)
        {
            return Err(refuse(observed, InvalidSignature));
        }
        let credential = fact
            .credential_id
            .ok_or_else(|| refuse(observed, UnreadableSecret))?;
        let secret = facts.secret(credential, None).await.map_err(|error| {
            observed.failure = Some(UnreadableSecret);
            signature_read_error(&error)
        })?;
        let key = HmacCredential::parse_secret(secret.expose())
            .ok_or_else(|| refuse(observed, UnreadableSecret))?;
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes())
            .map_err(|_| refuse(observed, UnreadableSecret))?;
        mac.update(body);
        mac.verify_slice(signature.as_bytes())
            .map_err(|_| refuse(observed, InvalidSignature))?;
        Ok(fact.service_principal_id)
    }

    async fn authenticate_session(
        &self,
        token: &str,
        project: &wamn_registry::ProjectId,
        request: &AuthenticationRequest<'_>,
    ) -> Result<AuthenticatedCaller, AuthRejection> {
        let token = self
            .verifier
            .as_ref()
            .ok_or_else(unauthorized)?
            .verify(token)
            .await
            .map_err(|error| {
                if error.key_fetch_failed() {
                    tracing::warn!(
                        project_env = %request.target,
                        attachment_id = %request.attachment_id,
                        error = %error,
                        "session signing keys unavailable"
                    );
                    authentication_unavailable()
                } else {
                    unauthorized()
                }
            })?;
        let principal = self
            .postgres
            .resolve_subject(project, request.target, token.issuer(), token.subject())
            .await
            .map_err(|error| {
                tracing::warn!(error = %error, "project subject read unavailable");
                authentication_unavailable()
            })?
            .ok_or_else(unauthorized)?;
        let permissions = self
            .postgres
            .user_operation_permissions(project, request.target, &principal)
            .instrument(tracing::info_span!("wamn.auth.permissions"))
            .await
            .map_err(|error| {
                tracing::warn!(error = %error, "route operation grants unavailable");
                authentication_unavailable()
            })?;
        if !token.is_current() || !permissions.user {
            return Err(unauthorized());
        }
        let active_role = permissions.active_role();
        Ok(AuthenticatedCaller::new(
            request.attachment_id.clone(),
            principal,
            CredentialType::Session,
            permissions.admin,
            permissions.references.into_iter().collect(),
            active_role,
        ))
    }
}

#[async_trait::async_trait]
impl RouteAuthenticator for PlatformRouteAuthenticator {
    async fn inactive(&self, target: &wamn_registry::ProjectEnvKey) -> anyhow::Result<bool> {
        let coordinate = wamn_registry::ProjectEnvKey::triple(target);
        self.postgres
            .env_inactive(&coordinate.project, target)
            .await
    }

    async fn authenticate(
        &self,
        request: AuthenticationRequest<'_>,
        observed: &mut SignatureObservation,
    ) -> Result<Option<AuthenticatedCaller>, AuthRejection> {
        let coordinate = wamn_registry::ProjectEnvKey::triple(request.target);
        let project = &coordinate.project;
        if let AttachmentAuthPolicy::Signature { header, credential } = request.policy {
            let principal = self
                .authenticate_signature(
                    self.connection_facts(request.target)
                        .inspect_err(|_| {
                            observed.failure = Some(SignatureFailure::ConnectionUnavailable);
                        })?
                        .as_ref(),
                    header,
                    credential,
                    request.headers,
                    request.body,
                    observed,
                )
                .await?;
            let grants = self
                .postgres
                .principal_grants(project, request.target, &principal)
                .await
                .map_err(|error| {
                    observed.failure = Some(SignatureFailure::ConnectionUnavailable);
                    signature_read_error(&error)
                })?;
            if !grants.active || grants.user {
                return Err(refuse(observed, SignatureFailure::CallerRefused));
            }
            let permissions = held_grants(&grants);
            return Ok(Some(AuthenticatedCaller::new(
                request.attachment_id.clone(),
                principal,
                CredentialType::Connection,
                permissions.admin,
                permissions.references.into_iter().collect(),
                None,
            )));
        }
        if *request.policy == AttachmentAuthPolicy::None {
            return Ok(None);
        }
        let token = match route_credential(&request)? {
            RouteCredential::Session(token) => {
                return self
                    .authenticate_session(token, project, &request)
                    .await
                    .map(Some);
            }
            RouteCredential::Pat(token) => token,
        };
        let AuthenticationRequest {
            target,
            attachment_id,
            ..
        } = request;
        let span = tracing::info_span!(
            target: "wamn::route",
            "wamn.route.authenticate",
            wamn.attachment_id = %attachment_id,
        );
        async {
            let token = token.parse::<PatToken>().map_err(|_| unauthorized())?;
            let principal = self
                .postgres
                .route_pat(project, target, &token)
                .instrument(tracing::info_span!("wamn.auth.identity"))
                .await
                .map_err(|error| {
                    tracing::warn!(error = %error, "route PAT authentication unavailable");
                    authentication_unavailable()
                })?
                .ok_or_else(unauthorized)?;
            if let Some(id) = principal.subject.strip_prefix("connection-") {
                let connection = id.parse::<uuid::Uuid>().map_err(|_| unauthorized())?;
                let facts = self.connection_facts(target)?;
                let active = facts
                    .connection(&connection)
                    .await
                    .map_err(|_| authentication_unavailable())?;
                if !active.is_some_and(|fact| {
                    fact.status == ConnectionStatus::Active
                        && fact.service_principal_id == principal.principal
                }) {
                    return Err(unauthorized());
                }
            }
            // A service receives its roles through `wamn grant-role`.
            let grants = self
                .postgres
                .principal_grants(project, target, &principal.principal)
                .instrument(tracing::info_span!("wamn.auth.permissions"))
                .await
                .map_err(|error| {
                    tracing::warn!(error = %error, "route operation grants unavailable");
                    authentication_unavailable()
                })?;
            if !grants.active || std::time::SystemTime::now() >= principal.deadline {
                return Err(unauthorized());
            }
            let permissions = held_grants(&grants);
            let active_role = permissions.pat_role();
            Ok(Some(AuthenticatedCaller::new(
                attachment_id.clone(),
                principal.principal,
                CredentialType::Pat,
                permissions.admin,
                permissions.references.into_iter().collect(),
                active_role,
            )))
        }
        .instrument(span)
        .await
    }
}

/// Authenticate the bearer identity for a control endpoint. Control reads eligibility in SQL.
#[derive(Debug)]
pub struct ControlRouteAuthenticator {
    verifier: AccessTokenVerifier,
}

impl ControlRouteAuthenticator {
    /// Use the verifier bound to the configured control org.
    pub fn new(verifier: AccessTokenVerifier) -> Self {
        Self { verifier }
    }

    /// Verify the bearer subject and recover the system principal UUID.
    pub async fn authenticate_control(
        &self,
        attachment_id: &wamn_package::canonical_name::CanonicalName,
        headers: &[Header],
    ) -> Result<AuthenticatedCaller, AuthRejection> {
        let token = self
            .verifier
            .verify(required_bearer_token(headers)?)
            .await
            .map_err(|error| {
                if error.key_fetch_failed() {
                    authentication_unavailable()
                } else {
                    unauthorized()
                }
            })?;
        let principal = token.subject().parse().map_err(|_| unauthorized())?;
        if !token.is_current() {
            return Err(unauthorized());
        }
        Ok(AuthenticatedCaller::new(
            attachment_id.clone(),
            principal,
            CredentialType::Session,
            false,
            HashSet::default(),
            None,
        ))
    }
}

#[derive(Clone, Copy)]
enum RouteCredential<'a> {
    /// An RFC 9068 access token.
    Session(&'a str),
    /// A personal access token.
    Pat(&'a str),
}

/// Hand-written so a debug print never shows the token.
impl std::fmt::Debug for RouteCredential<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session(_) => formatter.write_str("Session"),
            Self::Pat(_) => formatter.write_str("Pat"),
        }
    }
}

/// Select one bearer credential from the route policy and the PAT prefix.
fn route_credential<'a>(
    request: &AuthenticationRequest<'a>,
) -> Result<RouteCredential<'a>, AuthRejection> {
    let policy = request.policy;
    if matches!(policy, AttachmentAuthPolicy::Signature { .. }) {
        return Err(signature_unauthorized());
    }
    let token = required_bearer_token(request.headers)?;
    if policy.allows_pat() && (!policy.allows_session() || token.starts_with(PAT_TOKEN_PREFIX)) {
        return Ok(RouteCredential::Pat(token));
    }
    if policy.allows_session() {
        return Ok(RouteCredential::Session(token));
    }
    Err(unauthorized())
}

/// Extract one standard bearer presentation without exposing why it failed.
fn bearer_token(headers: &[Header]) -> Option<&str> {
    let mut values = headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case("authorization"));
    let value = values.next()?.value.as_str();
    if values.next().is_some() {
        return None;
    }
    let mut fields = value.split_ascii_whitespace();
    let scheme = fields.next()?;
    let token = fields.next()?;
    (scheme.eq_ignore_ascii_case("bearer") && fields.next().is_none()).then_some(token)
}

/// The one standard bearer token, or the opaque refusal.
fn required_bearer_token(headers: &[Header]) -> Result<&str, AuthRejection> {
    bearer_token(headers).ok_or_else(unauthorized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn signature_returns_503_when_the_project_database_is_unavailable() {
        let provider = wamn_postgres::StaticCredentialProvider::default();
        let database = wamn_postgres::WamnPostgres::with_provider(Arc::new(provider));
        let store = Arc::new(Authorization::new(Arc::new(database)));
        let facts = Arc::clone(&store)
            .facts(Arc::new(wamn_app::app_config::AppConfig {
                org: "org".parse().unwrap(),
                project: "project".parse().unwrap(),
                env: "dev".parse().unwrap(),
                app: "app".parse().unwrap(),
                grant_cache_seconds: 0,
                screen_topics: std::collections::BTreeMap::new(),
                components: Vec::new(),
                connections: Vec::new(),
            }))
            .unwrap();
        let header = Header {
            name: "signature".into(),
            value: format!("sha256={}", "0".repeat(64)),
        };
        let rejection = PlatformRouteAuthenticator::new(store, None)
            .authenticate_signature(
                &facts,
                "signature",
                "org:org:webhook",
                &[header],
                b"",
                &mut SignatureObservation::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(rejection.status, 503);
    }

    #[test]
    fn bearer_parsing_has_one_success_shape_and_one_opaque_refusal_class() {
        let header = |name: &str, value: &str| Header {
            name: name.to_string(),
            value: value.to_string(),
        };
        assert_eq!(
            bearer_token(&[header("Authorization", "bEaReR secret")]),
            Some("secret")
        );
        for refused in [
            vec![],
            vec![header("authorization", "Basic secret")],
            vec![header("authorization", "Bearer")],
            vec![header("authorization", "Bearer secret extra")],
            vec![
                header("authorization", "Bearer first"),
                header("Authorization", "Bearer second"),
            ],
        ] {
            let rejection = required_bearer_token(&refused)
                .expect_err("every malformed bearer presentation refuses");
            assert_eq!(rejection.status, 401);
            assert_eq!(rejection.code, "unauthorized");
        }
    }
}
