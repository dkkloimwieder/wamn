//! Pinned HTTP transport, authentication, and candidate checks.

use bytes::Bytes;
use hyper::header::{AUTHORIZATION, HeaderMap};
use wamn_authority::CanonicalHttpTarget;
use wamn_authority::connection::ConnectionError;
use wamn_authority::connection_authority::{
    AuthorityDecision, AuthorityError, AuthorityErrorType, HttpConnectionAuthority, HttpScheme,
    bound_http_target, bound_oauth_token, resolve_http_request,
};
use wamn_connection::bound_http::{
    Attempt, BoundHttp, Call, Header, Observation, Request, Response,
};
use wamn_connection::connection_facts::{ConnectionDefinition, ConnectionFacts};
use wamn_connection_type::http_auth::{AuthType, OAuth, reserved_header};

mod authentication;
mod dns;
mod jwt;
pub mod native_routes;
mod network_policy;
pub use network_policy::{object_store_address_rule, permits_cloud_address};
pub mod transport;
pub mod wasm_authority;

use crate::oauth::Request as Oauth2Request;
use dns::TokioDnsResolver;
use transport::HttpTransport;

/// The part of the HTTP authentication input that failed validation.
#[derive(Debug)]
pub enum CredentialValidationError {
    Parameters,
    Credential,
}

impl std::fmt::Display for CredentialValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parameters => formatter.write_str("invalid HTTP authentication parameters"),
            Self::Credential => formatter.write_str("invalid HTTP credential"),
        }
    }
}

impl std::error::Error for CredentialValidationError {}

/// Apply the HTTP authentication rules before control writes a connection.
pub fn validate_credential(
    auth_type: &str,
    parameters: Option<&serde_json::Value>,
    material: Option<&str>,
) -> Result<(), CredentialValidationError> {
    use CredentialValidationError::{Credential, Parameters};

    let auth = AuthType::parse(auth_type, parameters).map_err(|_| Parameters)?;
    if let AuthType::AwsSigv4 { region, service } = &auth {
        authentication::validate_aws_parameters(region, service).map_err(|_| Parameters)?;
    }
    match auth {
        AuthType::OAuth(
            OAuth::ClientCredentials(parameters) | OAuth::AuthorizationCode(parameters),
        ) => {
            let parameters = parameters.map_err(|_| Parameters)?;
            oauth::token_url(&parameters.client_id, parameters.token_url)
                .map_err(|_| Parameters)?;
            material.map_or(Ok(()), |value| oauth::parse_credential(value).map(drop))
        }
        AuthType::OAuth(OAuth::ClientAssertion(parameters)) => {
            let parameters = parameters.map_err(|_| Parameters)?;
            oauth::token_url(&parameters.client_id, parameters.token_url)
                .map_err(|_| Parameters)?;
            material.map_or(Ok(()), |value| {
                jwt::validate_credential(&parameters.algorithm, value)
            })
        }
        AuthType::OAuth(OAuth::JwtBearer(parameters)) => {
            let parameters = parameters.map_err(|_| Parameters)?;
            oauth::token_url(&parameters.issuer, parameters.token_url).map_err(|_| Parameters)?;
            material.map_or(Ok(()), |value| {
                jwt::validate_credential(&parameters.algorithm, value)
            })
        }
        auth => material.map_or(Ok(()), |value| {
            authentication::validate_credential(&auth, value)
        }),
    }
    .map_err(|_| Credential)
}

#[async_trait::async_trait]
impl BoundHttp for HttpTransport {
    async fn attempt_observed(
        &self,
        call: &Call<'_>,
        attempt: Attempt<'_>,
        observed: &mut Observation,
    ) -> Result<(Response, Option<String>), ConnectionError> {
        *observed = Observation::default();
        let transport = self.for_invocation(call.execution, call.target, call.host_policy);
        let result = transport.send_bound(call, attempt, observed).await;
        observed.cancelled = transport.was_cancelled();
        result
    }
}

impl HttpTransport {
    async fn send_bound(
        &self,
        call: &Call<'_>,
        attempt: Attempt<'_>,
        observed: &mut Observation,
    ) -> Result<(Response, Option<String>), ConnectionError> {
        if self.deadline() <= tokio::time::Instant::now() {
            return Err(ConnectionError::Timeout);
        }
        let Attempt {
            answer,
            material,
            rejected,
        } = attempt;
        let request = call.request;
        let target = wamn_authority::normalize_portable_http_target(&request.path_and_query)
            .map_err(|_| ConnectionError::AuthorityDenied)?;
        let ConnectionDefinition::Http { authority, auth } = &answer.definition else {
            return Err(ConnectionError::AuthorityDenied);
        };
        let authority = authority
            .as_ref()
            .map_err(|_| ConnectionError::AuthorityDenied)?;
        let mut decision = resolve(self, authority, &target)
            .await
            .map_err(|_| ConnectionError::AuthorityDenied)?;
        let auth = auth
            .as_ref()
            .map_err(|_| ConnectionError::CredentialUnavailable)?;
        let (headers, token) = if let AuthType::OAuth(auth) = auth {
            let principal = (call.principal)().ok_or(ConnectionError::AttestationInvalid)?;
            let token = oauth2_token(
                call.facts,
                principal,
                authority,
                (auth, material),
                (call.connection, answer.fact.active_generation),
                rejected,
                self,
            )
            .await?;
            (
                authentication::credential_header(AUTHORIZATION, format!("Bearer {token}"))?,
                Some(token),
            )
        } else {
            (
                authentication::headers(auth, material, request, &mut decision)?,
                None,
            )
        };
        let mut response = execute(self, decision, request, headers, observed).await?;
        response
            .external_system
            .clone_from(&answer.generation.external_system);
        Ok((response, token))
    }
}
async fn oauth2_token(
    facts: &ConnectionFacts,
    principal: wamn_identity_protocol::PrincipalId,
    authority: &HttpConnectionAuthority,
    (auth, material): (&OAuth, Option<&str>),
    (connection, generation): (uuid::Uuid, i64),
    rejected: Option<&str>,
    transport: &HttpTransport,
) -> Result<String, ConnectionError> {
    let envelope = facts
        .oauth_encryption()
        .ok_or(ConnectionError::CredentialUnavailable)?;
    let authorization_code = matches!(auth, OAuth::AuthorizationCode(_));
    let available = wamn_connection::oauth_token::get(
        wamn_connection::oauth_token::Request {
            reader: facts.reader(),
            principal,
            project: facts.project(),
            env: facts.env(),
            connection,
            generation,
            authorization_code,
            deadline: transport.deadline(),
            rejected,
        },
        &envelope,
        |old| async move {
            let refresh = if authorization_code {
                Some(
                    old.and_then(|token| token.refresh_token)
                        .ok_or_else(|| anyhow::anyhow!("OAuth refresh token missing"))?,
                )
            } else {
                None
            };
            let request = oauth2_request(auth, material, refresh.as_deref())
                .map_err(|_| anyhow::anyhow!("OAuth credential unavailable"))?;
            let decision = token_endpoint(
                authority,
                request.token_authority,
                request.token_url,
                transport,
            )
            .await?;
            let token = request
                .exchange(&oauth::Transport::new(transport, decision))
                .await
                .map_err(|_| anyhow::anyhow!("OAuth provider unavailable"))?;
            Ok(wamn_connection::oauth_token::Fetched {
                token: wamn_connection::oauth_token::Token {
                    access_token: Some(token.access_token),
                    refresh_token: token.refresh_token,
                },
                expires_in: token.expires_in,
            })
        },
    )
    .await
    .map_err(|error| {
        if error.unauthorized {
            ConnectionError::Unauthorized
        } else {
            ConnectionError::CredentialUnavailable
        }
    })?;
    Ok(available.token)
}
async fn execute(
    transport: &HttpTransport,
    decision: wamn_authority::connection_authority::AuthorityDecision,
    request: &Request,
    credentials: HeaderMap,
    observed: &mut Observation,
) -> Result<Response, ConnectionError> {
    if request
        .body
        .as_ref()
        .is_some_and(|body| body.len() > transport::MAX_BODY_BYTES)
    {
        return Err(ConnectionError::Incompatible);
    }
    let method = hyper::Method::from_bytes(request.method.as_bytes())
        .map_err(|_| ConnectionError::Incompatible)?;
    let headers = outbound_headers(request, credentials)?;
    let body = request.body.clone().unwrap_or_default();
    let mut outbound = hyper::Request::builder()
        .method(method)
        .uri(decision.logical_url.as_ref())
        .body(body)
        .map_err(|_| ConnectionError::Incompatible)?;
    *outbound.headers_mut() = headers;
    let dispatched = Some(&mut observed.dispatched);
    transport
        .send_into(&decision, outbound, dispatched, |parts| {
            &mut observed
                .partial
                .insert(Response {
                    external_system: None,
                    status: parts.status.as_u16(),
                    headers: parts
                        .headers
                        .iter()
                        .map(|(name, value)| Header {
                            name: name.as_str().to_string(),
                            value: value.as_bytes().to_vec(),
                        })
                        .collect(),
                    body: Vec::new(),
                })
                .body
        })
        .await
        .map_err(|error| {
            if error.is_before_dispatch() {
                ConnectionError::ClientUnavailable
            } else if error.is_response_lost() {
                ConnectionError::ResponseLost
            } else if error.is_timeout() {
                ConnectionError::Timeout
            } else {
                ConnectionError::Transport(error.to_string())
            }
        })?;
    observed.dispatched = false;
    Ok(observed
        .partial
        .take()
        .expect("a completed HTTP response has a head"))
}

fn oauth2_request<'a>(
    auth: &'a OAuth,
    material: Option<&str>,
    refresh_token: Option<&str>,
) -> Result<Oauth2Request<'a>, ConnectionError> {
    let unavailable = |_| ConnectionError::CredentialUnavailable;
    match auth {
        OAuth::ClientAssertion(parameters) => jwt::request(
            parameters.as_ref().map_err(unavailable)?,
            material,
            chrono::Utc::now().timestamp(),
        ),
        OAuth::JwtBearer(parameters) => jwt::bearer(
            parameters.as_ref().map_err(unavailable)?,
            material,
            chrono::Utc::now().timestamp(),
        ),
        OAuth::ClientCredentials(parameters) | OAuth::AuthorizationCode(parameters) => {
            Oauth2Request::credentials(
                parameters.as_ref().map_err(unavailable)?,
                material,
                refresh_token,
            )
        }
    }
}

/// Apply the same origin, path, address, and pinning rules to every OAuth grant.
pub(crate) async fn token_endpoint(
    connection: &HttpConnectionAuthority,
    token_authority: Option<&str>,
    token_url: &str,
    transport: &HttpTransport,
) -> Result<AuthorityDecision, AuthorityError> {
    resolve_token_endpoint(connection, token_authority, token_url, transport)
        .await
        .inspect_err(|error| {
            if error.error_type() == AuthorityErrorType::DnsResolutionFailed {
                tracing::warn!(
                    category = "transport",
                    "OAuth token endpoint DNS resolution failed"
                );
            }
        })
}

async fn resolve_token_endpoint(
    connection: &HttpConnectionAuthority,
    token_authority: Option<&str>,
    token_url: &str,
    transport: &HttpTransport,
) -> Result<AuthorityDecision, AuthorityError> {
    let (authority, target, endpoint) = bound_oauth_token(connection, token_authority, token_url)?;
    let mut decision = resolve(transport, &authority, &target).await?;
    decision.logical_url = endpoint;
    Ok(decision)
}

async fn resolve(
    transport: &HttpTransport,
    authority: &HttpConnectionAuthority,
    target: &CanonicalHttpTarget,
) -> Result<AuthorityDecision, AuthorityError> {
    resolve_http_request(
        authority,
        target,
        transport.host_policy(),
        &|address| network_policy::allows(transport.addresses(), address),
        &TokioDnsResolver {
            deadline: transport.deadline(),
            transport,
        },
    )
    .await
}

fn outbound_headers(
    request: &Request,
    credentials: HeaderMap,
) -> Result<HeaderMap, ConnectionError> {
    // Bound guest-controlled fields before copying them into a HeaderMap.
    // The transport repeats these bounds after credentials and trace injection.
    let header_bytes = request.headers.iter().try_fold(0usize, |total, header| {
        total
            .checked_add(header.name.len())?
            .checked_add(header.value.len())
    });
    if request.headers.len() > transport::MAX_HEADERS
        || header_bytes.is_none_or(|size| size > transport::MAX_HEADER_BYTES)
        || request
            .idempotency_key
            .as_ref()
            .is_some_and(|key| key.len() > transport::MAX_HEADER_BYTES)
    {
        return Err(ConnectionError::Incompatible);
    }
    let mut headers = HeaderMap::new();
    for header in &request.headers {
        let name = hyper::header::HeaderName::from_bytes(header.name.as_bytes())
            .map_err(|_| ConnectionError::AuthorityDenied)?;
        if matches!(name.as_str(), "x-http-method-override" | "x-http-method") {
            continue;
        }
        if reserved_header(&name) {
            return Err(ConnectionError::AuthorityDenied);
        }
        let value = hyper::header::HeaderValue::from_bytes(&header.value)
            .map_err(|_| ConnectionError::AuthorityDenied)?;
        headers.append(name, value);
    }
    headers.extend(credentials);
    if let Some(key) = &request.idempotency_key {
        let value =
            hyper::header::HeaderValue::from_str(key).map_err(|_| ConnectionError::Incompatible)?;
        headers.insert("idempotency-key", value);
    }
    inject_trace_context(&mut headers);
    Ok(headers)
}

/// The W3C fields of the effect span, written onto one outbound request.
///
/// A field the guest already sent stays: `packages/guests/http-request`
/// forwards its node context's traceparent with `push_header_unless_present`,
/// and the host adds context rather than rewriting the guest's.
struct TraceContextHeaders<'a> {
    headers: &'a mut hyper::header::HeaderMap,
}

impl opentelemetry::propagation::Injector for TraceContextHeaders<'_> {
    fn set(&mut self, key: &str, value: String) {
        // The W3C propagator writes `tracestate` even when the context carries
        // none, and an empty field is not a field.
        if value.is_empty() {
            return;
        }
        let Ok(name) = hyper::header::HeaderName::from_bytes(key.as_bytes()) else {
            return;
        };
        if self.headers.contains_key(&name) {
            return;
        }
        let Ok(value) = hyper::header::HeaderValue::from_str(&value) else {
            return;
        };
        self.headers.insert(name, value);
    }
}

/// Use the propagator to add the current `tracing` span's context to the headers.
pub fn inject_trace_context(headers: &mut hyper::header::HeaderMap) {
    use tracing_opentelemetry::OpenTelemetrySpanExt as _;

    let context = tracing::Span::current().context();
    opentelemetry::global::get_text_map_propagator(|propagator| {
        propagator.inject_context(&context, &mut TraceContextHeaders { headers });
    });
}

/// A refusal from a candidate HTTP connection test.
#[derive(Debug, PartialEq, Eq)]
pub enum HealthError {
    NeedsAuthorizedToken,
    Status(u16),
    Unavailable,
}

impl std::fmt::Display for HealthError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsAuthorizedToken => formatter.write_str("needs an authorized token"),
            Self::Status(status) => write!(formatter, "{status}"),
            Self::Unavailable => formatter.write_str("HTTP health failed"),
        }
    }
}

impl std::error::Error for HealthError {}

/// Refuse tests that require a token from an authorization callback.
pub fn check_health_authentication(auth_type: &str) -> Result<(), HealthError> {
    if auth_type == "oauth2_authorization_code" {
        return Err(HealthError::NeedsAuthorizedToken);
    }
    Ok(())
}

/// Test candidate HTTP parameters without writing connection facts.
pub async fn health(
    transport: &HttpTransport,
    parameters: &serde_json::Value,
    auth_type: &str,
    credential: Option<&str>,
) -> Result<(), HealthError> {
    check_health_authentication(auth_type)?;
    async {
        let authority =
            wamn_authority::connection_authority::parse_http_definition(parameters).ok()?;
        if authority.authority().scheme() != HttpScheme::Https {
            return None;
        }
        let (target, endpoint) =
            bound_http_target(&authority, authority.canonical_base_url()).ok()?;
        let mut decision = resolve(transport, &authority, &target).await.ok()?;
        decision.logical_url = endpoint;
        let request = Request {
            method: "HEAD".into(),
            path_and_query: "/".into(),
            headers: Vec::new(),
            body: None,
            idempotency_key: None,
        };
        let auth = AuthType::parse(auth_type, parameters.get("auth")).ok()?;
        let headers = if let AuthType::OAuth(
            auth @ (OAuth::ClientCredentials(_) | OAuth::ClientAssertion(_) | OAuth::JwtBearer(_)),
        ) = &auth
        {
            let token_request = oauth2_request(auth, credential, None).ok()?;
            let token_decision = token_endpoint(
                &authority,
                token_request.token_authority,
                token_request.token_url,
                transport,
            )
            .await
            .ok()?;
            let token = token_request
                .exchange(&oauth::Transport::new(transport, token_decision))
                .await
                .ok()?;
            authentication::credential_header(
                AUTHORIZATION,
                format!("Bearer {}", token.access_token),
            )
            .ok()?
        } else {
            authentication::headers(&auth, credential, &request, &mut decision).ok()?
        };
        let headers = outbound_headers(&request, headers).ok()?;
        let mut outbound = hyper::Request::builder()
            .method("HEAD")
            .uri(decision.logical_url.as_ref())
            .body(Bytes::new())
            .ok()?;
        *outbound.headers_mut() = headers;
        let response = transport.send_once(&decision, outbound).await.ok()?;
        Some(response.status().as_u16())
    }
    .await
    .ok_or(HealthError::Unavailable)
    .and_then(health_status)
}

fn health_status(status: u16) -> Result<(), HealthError> {
    if matches!(status, 401 | 403 | 500..=599) {
        Err(HealthError::Status(status))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use wamn_connection::bound_http::Target;

    use crate::test_util::{effect_request, interface_address};

    mod oauth2_tests;
    mod outside_call_tests;

    #[tokio::test]
    async fn dispatch_requires_a_ready_connection() {
        use tokio::io::AsyncReadExt as _;
        use wamn_authority::connection_authority::{TlsPolicy, parse_http_connection_authority};

        enum Peer {
            Closed,
            FailedTls,
            NoAnswer,
            Cancel,
        }
        let execution: Arc<dyn wamn_app::InvocationLifetime> =
            Arc::new(wamn_engine::invocation_scope::InvocationExecution::default());
        let transport = HttpTransport::new().unwrap().for_invocation(
            &execution,
            Target::Local,
            &wamn_plugin::host_policy::CONNECTION_HOST_POLICY,
        );
        let request = effect_request(Vec::new());
        let target =
            wamn_authority::normalize_portable_http_target(&request.path_and_query).unwrap();
        for peer in [Peer::Closed, Peer::FailedTls, Peer::NoAnswer, Peer::Cancel] {
            let listener = tokio::net::TcpListener::bind((interface_address(), 0))
                .await
                .unwrap();
            let (scheme, tls) = match peer {
                Peer::FailedTls => ("https", TlsPolicy::VerifyAuthority),
                _ => ("http", TlsPolicy::Disabled),
            };
            let authority = parse_http_connection_authority(
                &format!("{scheme}://{}/", listener.local_addr().unwrap()),
                tls,
            )
            .unwrap();
            let decision = resolve(&transport, &authority, &target).await.unwrap();
            let mut observed = Observation::default();
            {
                let socket;
                let call = execute(
                    &transport,
                    decision,
                    &request,
                    HeaderMap::new(),
                    &mut observed,
                );
                tokio::pin!(call);
                if matches!(peer, Peer::Closed) {
                    drop(listener);
                    assert!(call.await.is_err());
                } else {
                    let read = async {
                        let (mut socket, _) = listener.accept().await.unwrap();
                        socket.read_u8().await.unwrap();
                        socket
                    };
                    socket = tokio::select! {
                        socket = read => socket,
                        _ = &mut call => panic!("call ended before the peer read any bytes"),
                    };
                    if !matches!(peer, Peer::Cancel) {
                        drop(socket);
                        assert!(call.await.is_err());
                    }
                }
            }
            assert_eq!(
                observed.dispatched,
                matches!(peer, Peer::NoAnswer | Peer::Cancel)
            );
        }
    }

    #[tokio::test]
    async fn truncated_response_keeps_head_and_received_bytes() {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
        use wamn_authority::connection_authority::{TlsPolicy, parse_http_connection_authority};

        let listener = tokio::net::TcpListener::bind((interface_address(), 0))
            .await
            .unwrap();
        let authority = parse_http_connection_authority(
            &format!("http://{}/", listener.local_addr().unwrap()),
            TlsPolicy::Disabled,
        )
        .unwrap();
        let execution: Arc<dyn wamn_app::InvocationLifetime> =
            Arc::new(wamn_engine::invocation_scope::InvocationExecution::default());
        let transport = HttpTransport::new().unwrap().for_invocation(
            &execution,
            Target::Local,
            &wamn_plugin::host_policy::CONNECTION_HOST_POLICY,
        );
        let request = effect_request(Vec::new());
        let target =
            wamn_authority::normalize_portable_http_target(&request.path_and_query).unwrap();
        let decision = resolve(&transport, &authority, &target).await.unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut lines = BufReader::new(&mut socket).lines();
            while let Some(line) = lines.next_line().await.unwrap() {
                if line.is_empty() {
                    break;
                }
            }
            socket
                .write_all(
                    b"HTTP/1.1 503 Unavailable\r\nContent-Length: 9\r\nX-Tag: one\r\n\r\npart",
                )
                .await
                .unwrap();
        });
        let mut observed = Observation::default();
        let result = execute(
            &transport,
            decision,
            &request,
            HeaderMap::new(),
            &mut observed,
        )
        .await;
        server.await.unwrap();
        assert!(matches!(result, Err(ConnectionError::ResponseLost)));
        let received = observed.partial.unwrap();
        assert_eq!(received.status, 503);
        assert!(
            received
                .headers
                .iter()
                .any(|h| h.name == "x-tag" && h.value == b"one")
        );
        assert_eq!(received.body, b"part");
    }

    #[test]
    fn credential_validation_distinguishes_parameters_from_material() {
        use CredentialValidationError::{Credential, Parameters};
        use serde_json::json;

        // This PEM contains only the RSA version field.
        let unsigned_jwt_pem =
            "-----BEGIN RSA PRIVATE KEY-----\nMAMCAQA=\n-----END RSA PRIVATE KEY-----\n";
        jsonwebtoken::EncodingKey::from_rsa_pem(unsigned_jwt_pem.as_bytes())
            .expect("the PEM fixture parses before signing");
        let unsigned_jwt_material = json!({"private_key": unsigned_jwt_pem}).to_string();

        for (auth_type, parameters, valid_parameters, invalid_material) in [
            (
                "api_key",
                json!({"in": "header", "name": "host"}),
                json!({"in": "header", "name": "x-api-key"}),
                r#"{"key":"\n"}"#,
            ),
            (
                "api_key",
                json!({"in": "path", "name": "key"}),
                json!({"in": "query", "name": "key"}),
                r#"{"key":""}"#,
            ),
            (
                "hmac",
                json!({"algorithm": "sha1", "header": "x-signature"}),
                json!({"algorithm": "sha256", "header": "x-signature"}),
                r#"{"secret":""}"#,
            ),
            (
                "aws_sigv4",
                json!({"region": "region\n", "service": "s3"}),
                json!({"region": "us-east-1", "service": "s3"}),
                r#"{"access_key_id":"\n","secret_access_key":" "}"#,
            ),
            (
                "oauth2_client_credentials",
                json!({"client_id": "client", "token_url": "/token", "scopes": []}),
                json!({"client_id": "client", "token_url": "https://oauth.example/token", "scopes": []}),
                r#"{"client_secret":""}"#,
            ),
            (
                "oauth2_authorization_code",
                json!({
                    "client_id": "client",
                    "authorize_url": "https://oauth.example/authorize",
                    "token_url": "/token",
                    "scopes": [],
                }),
                json!({
                    "client_id": "client",
                    "authorize_url": "https://oauth.example/authorize",
                    "token_url": "https://oauth.example/token",
                    "scopes": [],
                }),
                r#"{"client_secret":""}"#,
            ),
            (
                "oauth2_client_credentials_jwt",
                json!({"client_id": "client", "token_url": "/token", "key_id": "test", "algorithm": "RS256"}),
                json!({"client_id": "client", "token_url": "https://oauth.example/token", "key_id": "test", "algorithm": "RS256"}),
                unsigned_jwt_material.as_str(),
            ),
            (
                "oauth2_jwt_bearer",
                json!({"issuer": "client", "token_url": "/token", "key_id": "test", "algorithm": "RS256"}),
                json!({"issuer": "client", "token_url": "https://oauth.example/token", "key_id": "test", "algorithm": "RS256"}),
                unsigned_jwt_material.as_str(),
            ),
        ] {
            assert!(
                matches!(
                    validate_credential(auth_type, Some(&parameters), None),
                    Err(Parameters)
                ),
                "{auth_type} parameters"
            );
            assert!(
                matches!(
                    validate_credential(auth_type, Some(&valid_parameters), Some(invalid_material)),
                    Err(Credential)
                ),
                "{auth_type} material"
            );
        }

        for auth_type in ["none", "http_basic"] {
            assert!(
                validate_credential(auth_type, None, None).is_ok(),
                "{auth_type}"
            );
            assert!(
                matches!(
                    validate_credential(auth_type, None, Some("{}")),
                    Err(Credential)
                ),
                "{auth_type} material"
            );
        }
    }

    #[test]
    fn guest_headers_cannot_supply_transport_or_proxy_authority() {
        for name in [
            "idempotency-key",
            "host",
            "content-length",
            "transfer-encoding",
            "proxy-authorization",
            "connection",
        ] {
            for name in [name.to_owned(), name.to_ascii_uppercase()] {
                let request = Request {
                    idempotency_key: Some("host".into()),
                    ..effect_request(vec![Header {
                        name,
                        value: b"guest".to_vec(),
                    }])
                };
                assert!(matches!(
                    outbound_headers(&request, HeaderMap::new()),
                    Err(ConnectionError::AuthorityDenied)
                ));
            }
        }
        let request = Request {
            idempotency_key: Some("host".into()),
            ..effect_request(vec![
                Header {
                    name: "x-http-method".into(),
                    value: b"DELETE".to_vec(),
                },
                Header {
                    name: "X-HTTP-Method-Override".into(),
                    value: b"PUT".to_vec(),
                },
            ])
        };
        let headers = outbound_headers(&request, HeaderMap::new()).unwrap();
        assert!(!headers.contains_key("x-http-method"));
        assert!(!headers.contains_key("x-http-method-override"));
        assert_eq!(request.method, "POST");
        assert_eq!(
            headers["idempotency-key"],
            request.idempotency_key.as_ref().unwrap()
        );
    }

    #[test]
    fn the_effect_span_is_injected_onto_the_outbound_request() {
        use opentelemetry::propagation::TextMapPropagator as _;
        use opentelemetry::trace::{TraceContextExt as _, TracerProvider as _};
        use tracing_opentelemetry::OpenTelemetrySpanExt as _;
        use tracing_subscriber::layer::SubscriberExt as _;

        let propagator = opentelemetry_sdk::propagation::TraceContextPropagator::new();
        opentelemetry::global::set_text_map_propagator(propagator.clone());
        let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder().build();
        let subscriber = tracing_subscriber::registry().with(
            tracing_opentelemetry::layer().with_tracer(provider.tracer("connection-http-test")),
        );
        let _guard = tracing::subscriber::set_default(subscriber);
        let span = tracing::info_span!("wamn.connection_http");
        let _entered = span.enter();
        let guest = HashMap::from([(
            "traceparent".to_owned(),
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".to_owned(),
        )]);
        let guest_context = propagator.extract(&guest);
        for (fields, expected) in [(HashMap::new(), span.context()), (guest, guest_context)] {
            let request = effect_request(
                fields
                    .into_iter()
                    .map(|(name, value)| Header {
                        name,
                        value: value.into_bytes(),
                    })
                    .collect(),
            );
            let headers = outbound_headers(&request, HeaderMap::new()).unwrap();
            assert!(!headers.contains_key("tracestate"));
            let fields: HashMap<String, String> = headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
                .collect();
            let actual = propagator.extract(&fields);
            let actual_span = actual.span();
            let actual = actual_span.span_context();
            let expected_span = expected.span();
            let expected = expected_span.span_context();
            assert!(actual.is_valid());
            assert_eq!(actual.trace_id(), expected.trace_id());
            assert_eq!(actual.span_id(), expected.span_id());
            assert_eq!(actual.trace_flags(), expected.trace_flags());
            assert_eq!(actual.trace_state(), expected.trace_state());
        }
    }
}

#[cfg(test)]
mod connection_mode_tests {
    #[test]
    fn health_refuses_auth_and_server_error_statuses() {
        for status in [200, 204, 301, 400, 404, 429] {
            super::health_status(status).unwrap();
        }
        for status in [401, 403, 500, 503, 599] {
            assert_eq!(
                super::health_status(status),
                Err(super::HealthError::Status(status))
            );
        }
    }
}

pub mod oauth;

/// HTTP fixtures for this crate's unit tests.
#[cfg(test)]
mod test_util;
