//! One OAuth protocol implementation over the caller's pinned HTTP transport.

use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointNotSet,
    EndpointSet, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, RefreshToken, Scope,
    TokenResponse as _, TokenUrl,
    basic::{
        BasicClient, BasicErrorResponse, BasicErrorResponseType, BasicTokenResponse, BasicTokenType,
    },
};
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, Ordering};

use wamn_authority::connection::ConnectionError;
use wamn_authority::connection_authority::{AuthorityDecision, parse_http_definition};
use wamn_connection::oauth_token::{Fetched, Token};
use wamn_connection_type::http_auth::{JwtBearerParameters, OAuthParameters};

use crate::transport::{HttpTransport, TransportError};

// The endpoint is required before any exchange can be built.
type Client =
    BasicClient<EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Credential {
    client_secret: String,
}
impl Drop for Credential {
    fn drop(&mut self) {
        use zeroize::Zeroize as _;
        self.client_secret.zeroize();
    }
}

pub(crate) struct Response {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<u64>,
}

enum Grant {
    Bearer {
        url: TokenUrl,
        assertion: String,
    },
    Credentials {
        client: Client,
        scope: Option<String>,
        assertion: Option<String>,
    },
    Refresh(Client, RefreshToken),
}

pub(crate) struct Request<'a> {
    pub token_url: &'a str,
    pub token_authority: Option<&'a str>,
    grant: Grant,
}

fn unavailable() -> ConnectionError {
    ConnectionError::CredentialUnavailable
}

pub(super) fn token_url(id: &str, url: String) -> Result<TokenUrl, ConnectionError> {
    if id.is_empty() {
        return Err(unavailable());
    }
    TokenUrl::new(url).map_err(|_| unavailable())
}

fn client(id: String, url: String) -> Result<Client, ConnectionError> {
    let url = token_url(&id, url)?;
    Ok(BasicClient::new(ClientId::new(id)).set_token_uri(url))
}

pub(super) fn parse_credential(material: &str) -> Result<Credential, ConnectionError> {
    let secret: Credential = crate::authentication::parse(material)?;
    if secret.client_secret.is_empty() {
        return Err(unavailable());
    }
    Ok(secret)
}

fn credential(
    parameters: &OAuthParameters,
    material: Option<&str>,
) -> Result<Client, ConnectionError> {
    let mut secret = parse_credential(material.ok_or_else(unavailable)?)?;
    Ok(
        client(parameters.client_id.clone(), parameters.token_url.clone())?
            .set_client_secret(ClientSecret::new(std::mem::take(&mut secret.client_secret))),
    )
}

pub(crate) struct Transport<'a> {
    http: &'a HttpTransport,
    decision: AuthorityDecision,
    refused: AtomicBool,
}

impl<'a> Transport<'a> {
    pub(crate) fn new(http: &'a HttpTransport, decision: AuthorityDecision) -> Self {
        Self {
            http,
            decision,
            refused: AtomicBool::new(false),
        }
    }
}

impl<'c> oauth2::AsyncHttpClient<'c> for Transport<'_> {
    type Error = crate::transport::TransportError;
    type Future = std::pin::Pin<
        Box<dyn Future<Output = Result<oauth2::HttpResponse, Self::Error>> + Send + 'c>,
    >;
    fn call(&'c self, request: oauth2::HttpRequest) -> Self::Future {
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let request = hyper::Request::from_parts(parts, bytes::Bytes::from(body));
            let response = self.http.send_once(&self.decision, request).await?;
            if response.status() != hyper::StatusCode::OK {
                self.refused.store(true, Ordering::Relaxed);
                tracing::warn!(
                    http_status = response.status().as_u16(),
                    "OAuth token endpoint refused request"
                );
            }
            Ok(response)
        })
    }
}

impl<'a> Request<'a> {
    pub(crate) fn credentials(
        parameters: &'a OAuthParameters,
        material: Option<&str>,
        refresh: Option<&str>,
    ) -> Result<Self, ConnectionError> {
        let client = credential(parameters, material)?;
        let grant = match refresh {
            Some(token) => Grant::Refresh(client, RefreshToken::new(token.to_owned())),
            None => Grant::Credentials {
                client,
                scope: (!parameters.scopes.is_empty()).then(|| parameters.scopes.join(" ")),
                assertion: None,
            },
        };
        Ok(Self {
            token_url: &parameters.token_url,
            token_authority: parameters.token_authority.as_deref(),
            grant,
        })
    }

    pub(crate) fn assertion(
        id: &str,
        url: &'a str,
        authority: Option<&'a str>,
        scope: Option<String>,
        assertion: String,
    ) -> Result<Self, ConnectionError> {
        Ok(Self {
            token_url: url,
            token_authority: authority,
            grant: Grant::Credentials {
                client: client(id.to_owned(), url.to_owned())?.set_auth_type(AuthType::RequestBody),
                scope,
                assertion: Some(assertion),
            },
        })
    }

    pub(crate) fn bearer(
        parameters: &'a JwtBearerParameters,
        assertion: String,
    ) -> Result<Self, ConnectionError> {
        let url = token_url(&parameters.issuer, parameters.token_url.clone())?;
        Ok(Self {
            token_url: &parameters.token_url,
            token_authority: parameters.token_authority.as_deref(),
            grant: Grant::Bearer { url, assertion },
        })
    }

    pub(crate) async fn exchange<'c, C>(&'c self, send: &'c C) -> Result<Response, ConnectionError>
    where
        C: oauth2::AsyncHttpClient<'c> + Sync,
        C::Future: Send,
    {
        let token = match &self.grant {
            Grant::Bearer { url, assertion } => {
                let body = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer")
                    .append_pair("assertion", assertion)
                    .finish();
                let request = hyper::Request::post(url.url().as_str())
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header("accept", "application/json")
                    .body(body.into_bytes())
                    .map_err(|_| unavailable())?;
                bearer_response(&send.call(request).await.map_err(|_| failed("transport"))?)
            }
            Grant::Credentials {
                client,
                scope,
                assertion,
            } => {
                let mut request = client.exchange_client_credentials();
                if let Some(scope) = scope {
                    request = request.add_extra_param("scope", scope);
                }
                if let Some(assertion) = assertion {
                    request = request
                        .add_extra_param(
                            "client_assertion_type",
                            "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
                        )
                        .add_extra_param("client_assertion", assertion);
                }
                request.request_async(send).await.map_err(exchange_error)
            }
            Grant::Refresh(client, token) => client
                .exchange_refresh_token(token)
                .request_async(send)
                .await
                .map_err(exchange_error),
        }?;
        token_response(&token).ok_or_else(|| failed("invalid_token"))
    }
}

fn token_response(token: &BasicTokenResponse) -> Option<Response> {
    let access = token.access_token().secret();
    if token.token_type() != &BasicTokenType::Bearer
        || access.is_empty()
        || !access
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte))
    {
        return None;
    }
    Some(Response {
        access_token: access.to_owned(),
        refresh_token: token.refresh_token().map(|token| token.secret().to_owned()),
        expires_in: token.expires_in().map(|duration| duration.as_secs()),
    })
}

fn failed(category: &'static str) -> ConnectionError {
    tracing::warn!(category, "OAuth token exchange failed");
    unavailable()
}

fn refused(response: Option<&BasicErrorResponse>) -> ConnectionError {
    let reason = provider_reason(response);
    let oauth_error = reason.as_str();
    tracing::warn!(oauth_error, "OAuth token request refused");
    unavailable()
}

fn exchange_error<E: std::error::Error + 'static>(
    error: oauth2::RequestTokenError<E, BasicErrorResponse>,
) -> ConnectionError {
    use oauth2::RequestTokenError;
    match error {
        RequestTokenError::ServerResponse(response) => refused(Some(&response)),
        RequestTokenError::Request(_) => failed("transport"),
        RequestTokenError::Parse(..) => failed("parse"),
        RequestTokenError::Other(_) => failed("other"),
    }
}

fn bearer_response(response: &oauth2::HttpResponse) -> Result<BasicTokenResponse, ConnectionError> {
    if response.status() != hyper::StatusCode::OK {
        return Err(refused(
            serde_json::from_slice(response.body()).ok().as_ref(),
        ));
    }
    let mut token: BasicTokenResponse =
        serde_json::from_slice(response.body()).map_err(|_| failed("parse"))?;
    token.set_refresh_token(None);
    Ok(token)
}

/// Build PKCE and the provider URL with the state.
pub fn authorize(
    parameters: &serde_json::Value,
    redirect: &str,
    state: String,
) -> Result<(String, String), ConnectionError> {
    let auth = OAuthParameters::deserialize(parameters).map_err(|_| unavailable())?;
    let url =
        AuthUrl::new(auth.authorize_url.ok_or_else(unavailable)?).map_err(|_| unavailable())?;
    if !matches!(url.url().scheme(), "http" | "https")
        || !url.url().username().is_empty()
        || url.url().password().is_some()
        || url.url().fragment().is_some()
    {
        return Err(unavailable());
    }
    let client = client(auth.client_id, auth.token_url)?
        .set_auth_uri(url)
        .set_redirect_uri(RedirectUrl::new(redirect.to_owned()).map_err(|_| unavailable())?);
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, _) = client
        .authorize_url(|| CsrfToken::new(state))
        .add_scopes(auth.scopes.into_iter().map(Scope::new))
        .set_pkce_challenge(challenge)
        .url();
    Ok((url.into(), verifier.secret().to_owned()))
}

/// Only standard OAuth codes and local reasons can reach the callback page.
#[derive(Debug)]
pub enum CodeExchangeError {
    Provider(BasicErrorResponseType),
    Timeout,
    Transport,
    InvalidResponse,
    EndpointRefused,
    Busy,
    Other,
}

impl CodeExchangeError {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Provider(BasicErrorResponseType::Extension(_)) | Self::Other => "other",
            Self::Provider(code) => code.as_ref(),
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::InvalidResponse => "invalid_response",
            Self::EndpointRefused => "endpoint_refused",
            Self::Busy => "busy",
        }
    }

    pub fn warn(&self) {
        tracing::warn!(reason = self.as_str(), "OAuth token exchange failed");
    }
}

fn provider_reason(response: Option<&BasicErrorResponse>) -> CodeExchangeError {
    match response.map(BasicErrorResponse::error) {
        None | Some(BasicErrorResponseType::Extension(_)) => CodeExchangeError::Other,
        Some(code) => CodeExchangeError::Provider(code.clone()),
    }
}

async fn request_code<'c, C>(
    client: &'c Client,
    code: String,
    verifier: String,
    send: &'c C,
    refused: &AtomicBool,
) -> Result<Response, CodeExchangeError>
where
    C: oauth2::AsyncHttpClient<'c, Error = TransportError> + Sync,
{
    use oauth2::RequestTokenError;

    let token = client
        .exchange_code(AuthorizationCode::new(code))
        .set_pkce_verifier(PkceCodeVerifier::new(verifier))
        .request_async(send)
        .await
        .map_err(|error| match error {
            RequestTokenError::ServerResponse(response) => provider_reason(Some(&response)),
            RequestTokenError::Request(error) if error.deadline_exceeded() => {
                CodeExchangeError::Timeout
            }
            RequestTokenError::Request(_) => CodeExchangeError::Transport,
            // oauth2 gives the same error for an unreadable success and an unreadable refusal.
            RequestTokenError::Parse(..) | RequestTokenError::Other(_) => {
                if refused.load(Ordering::Relaxed) {
                    CodeExchangeError::Other
                } else {
                    CodeExchangeError::InvalidResponse
                }
            }
        })?;
    token_response(&token).ok_or(CodeExchangeError::InvalidResponse)
}

/// Exchange a code at the token endpoint bound to the connection's authority.
pub async fn exchange_code(
    transport: &HttpTransport,
    parameters: &serde_json::Value,
    material: &str,
    redirect: &str,
    code: String,
    verifier: String,
) -> Result<Fetched, CodeExchangeError> {
    let token = async {
        let auth = OAuthParameters::deserialize(&parameters["auth"])
            .map_err(|_| CodeExchangeError::Other)?;
        let client = credential(&auth, Some(material))
            .map_err(|_| CodeExchangeError::Other)?
            .set_auth_type(AuthType::RequestBody)
            .set_redirect_uri(
                RedirectUrl::new(redirect.to_owned()).map_err(|_| CodeExchangeError::Other)?,
            );
        let authority =
            parse_http_definition(parameters).map_err(|_| CodeExchangeError::EndpointRefused)?;
        let resolve = crate::resolve_token_endpoint(
            &authority,
            auth.token_authority.as_deref(),
            &auth.token_url,
            transport,
        );
        // The resolver otherwise reports an elapsed deadline as a DNS failure.
        let decision = tokio::select! {
            biased;
            () = tokio::time::sleep_until(transport.deadline()) => return Err(CodeExchangeError::Timeout),
            decision = resolve => decision,
        }
        .map_err(|error| match error.error_type() {
            wamn_authority::connection_authority::AuthorityErrorType::DnsResolutionFailed => {
                CodeExchangeError::Transport
            }
            _ => CodeExchangeError::EndpointRefused,
        })?;
        let send = Transport::new(transport, decision);
        request_code(&client, code, verifier, &send, &send.refused).await
    }
    .await
    .inspect_err(CodeExchangeError::warn)?;
    Ok(Fetched {
        token: Token {
            access_token: Some(token.access_token),
            refresh_token: token.refresh_token,
        },
        expires_in: token.expires_in,
    })
}

#[tokio::test]
async fn oauth_failure_logs_only_standard_provider_codes() {
    use std::io::Read as _;
    use tracing::instrument::WithSubscriber as _;

    let request = Request::assertion(
        "client",
        "https://example.com/token",
        None,
        None,
        String::new(),
    )
    .unwrap();
    for (code, expected) in [
        ("invalid_grant", "invalid_grant"),
        ("private-extension", "other"),
    ] {
        let (mut reader, writer) = std::io::pipe().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(std::sync::Mutex::new(writer))
            .finish();
        let send = |_: oauth2::HttpRequest| {
            let body =
                serde_json::json!({"error": code, "error_description": "private-description"});
            std::future::ready(Ok::<_, std::convert::Infallible>(
                hyper::Response::builder()
                    .status(400)
                    .body(serde_json::to_vec(&body).unwrap())
                    .unwrap(),
            ))
        };
        assert!(
            request
                .exchange(&send)
                .with_subscriber(subscriber)
                .await
                .is_err()
        );
        let mut log = String::new();
        reader.read_to_string(&mut log).unwrap();
        assert!(log.contains(expected));
        assert!(!log.contains("private-"));
    }
}

#[tokio::test]
async fn code_exchange_classifies_token_endpoint_answers() {
    let client = client("client".into(), "https://example.com/token".into()).unwrap();
    for (status, body, expected) in [
        (401, r#"{"error":"invalid_client"}"#, "invalid_client"),
        (400, r#"{"error":"private-extension"}"#, "other"),
        (503, "unreadable", "other"),
        (200, "unreadable", "invalid_response"),
        (
            200,
            r#"{"token_type":"Bearer","access_token":""}"#,
            "invalid_response",
        ),
    ] {
        let send = |_| {
            std::future::ready(Ok(hyper::Response::builder()
                .status(status)
                .body(body.as_bytes().to_vec())
                .unwrap()))
        };
        let refused = AtomicBool::new(status != 200);
        let result = request_code(&client, String::new(), String::new(), &send, &refused).await;
        assert_eq!(result.err().unwrap().as_str(), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn code_exchange_reports_a_transport_timeout() {
    use crate::test_util::{CLIENT_ID, CLIENT_SECRET, interface_address};
    use wamn_connection::bound_http::Target;

    // Leave the TLS handshake unanswered until the transport deadline.
    let listener = tokio::net::TcpListener::bind((interface_address(), 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let transport =
        HttpTransport::from_tls(wamn_http_client::platform_tls().unwrap(), Target::Local);
    let parameters = serde_json::json!({
        "primary-authority": format!("https://{address}/"),
        "tls-verification": "verify-authority",
        "auth": {
            "client_id": CLIENT_ID, "scopes": [],
            "token_url": format!("https://{address}/token"),
        }
    });
    let material = serde_json::json!({"client_secret": CLIENT_SECRET}).to_string();
    let result = exchange_code(
        &transport,
        &parameters,
        &material,
        "https://example.com/oauth/callback",
        String::new(),
        String::new(),
    )
    .await;
    assert!(matches!(result, Err(CodeExchangeError::Timeout)));
}
