//! One OAuth protocol implementation over the caller's pinned HTTP transport.

use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointNotSet,
    EndpointSet, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, RefreshToken, Scope,
    TokenResponse as _, TokenUrl,
    basic::{BasicClient, BasicErrorResponseType, BasicTokenType},
};
use serde::Deserialize;

use wamn_authority::connection::ConnectionError;
use wamn_authority::connection_authority::parse_http_definition;
use wamn_connection::oauth_token::{Fetched, Token};
use wamn_connection_type::http_auth::OAuthParameters;

use crate::transport::HttpTransport;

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
    Credentials {
        scope: Option<String>,
        assertion: Option<String>,
    },
    Refresh(RefreshToken),
    Code {
        code: AuthorizationCode,
        verifier: PkceCodeVerifier,
    },
}

pub(crate) struct Request<'a> {
    pub token_url: &'a str,
    pub token_authority: Option<&'a str>,
    client: Client,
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
    pub http: &'a HttpTransport,
    pub decision: wamn_authority::connection_authority::AuthorityDecision,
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
                tracing::warn!(
                    http_status = response.status().as_u16(),
                    "OAuth token endpoint refused request"
                );
            }
            Ok(response.map(Vec::from))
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
            Some(token) => Grant::Refresh(RefreshToken::new(token.to_owned())),
            None => Grant::Credentials {
                scope: (!parameters.scopes.is_empty()).then(|| parameters.scopes.join(" ")),
                assertion: None,
            },
        };
        Ok(Self {
            token_url: &parameters.token_url,
            token_authority: parameters.token_authority.as_deref(),
            client,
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
            client: client(id.to_owned(), url.to_owned())?.set_auth_type(AuthType::RequestBody),
            token_url: url,
            token_authority: authority,
            grant: Grant::Credentials {
                scope,
                assertion: Some(assertion),
            },
        })
    }

    pub(crate) fn code(
        parameters: &'a OAuthParameters,
        material: &str,
        redirect: &str,
        code: String,
        verifier: String,
    ) -> Result<Self, ConnectionError> {
        let client = credential(parameters, Some(material))?;
        Ok(Self {
            token_url: &parameters.token_url,
            token_authority: parameters.token_authority.as_deref(),
            client: client
                .set_auth_type(AuthType::RequestBody)
                .set_redirect_uri(
                    RedirectUrl::new(redirect.to_owned()).map_err(|_| unavailable())?,
                ),
            grant: Grant::Code {
                code: AuthorizationCode::new(code),
                verifier: PkceCodeVerifier::new(verifier),
            },
        })
    }

    pub(crate) async fn exchange<'c, C>(&'c self, send: &'c C) -> Result<Response, ConnectionError>
    where
        C: oauth2::AsyncHttpClient<'c> + Sync,
        C::Future: Send,
    {
        let token = match &self.grant {
            Grant::Credentials { scope, assertion } => {
                let mut request = self.client.exchange_client_credentials();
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
                request.request_async(send).await
            }
            Grant::Refresh(token) => {
                self.client
                    .exchange_refresh_token(token)
                    .request_async(send)
                    .await
            }
            Grant::Code { code, verifier } => {
                self.client
                    .exchange_code(code.clone())
                    .set_pkce_verifier(PkceCodeVerifier::new(verifier.secret().to_owned()))
                    .request_async(send)
                    .await
            }
        }
        .map_err(|error| {
            use oauth2::RequestTokenError;
            match error {
                RequestTokenError::ServerResponse(response) => {
                    let oauth_error = match response.error() {
                        BasicErrorResponseType::Extension(_) => "other",
                        code => code.as_ref(),
                    };
                    tracing::warn!(oauth_error, "OAuth token request refused");
                }
                RequestTokenError::Request(_) => {
                    tracing::warn!(category = "transport", "OAuth token exchange failed");
                }
                RequestTokenError::Parse(..) => {
                    tracing::warn!(category = "parse", "OAuth token exchange failed");
                }
                RequestTokenError::Other(_) => {
                    tracing::warn!(category = "other", "OAuth token exchange failed");
                }
            }
            unavailable()
        })?;
        let access = token.access_token().secret();
        if token.token_type() != &BasicTokenType::Bearer
            || access.is_empty()
            || !access
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte))
        {
            tracing::warn!(category = "invalid_token", "OAuth token exchange failed");
            return Err(unavailable());
        }
        Ok(Response {
            access_token: access.to_owned(),
            refresh_token: token.refresh_token().map(|token| token.secret().to_owned()),
            expires_in: token.expires_in().map(|duration| duration.as_secs()),
        })
    }
}

/// Build state, PKCE and the provider URL together.
pub fn authorize(
    parameters: &serde_json::Value,
    redirect: &str,
    scope: &str,
) -> Result<(String, String, String), ConnectionError> {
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
    let (url, state) = client
        .authorize_url(|| {
            CsrfToken::new(format!(
                "{scope}/{}",
                CsrfToken::new_random_len(32).secret()
            ))
        })
        .add_scopes(auth.scopes.into_iter().map(Scope::new))
        .set_pkce_challenge(challenge)
        .url();
    Ok((
        url.into(),
        state.secret().to_owned(),
        verifier.secret().to_owned(),
    ))
}

/// A failed exchange with a reason safe to show on the callback page.
#[derive(Debug)]
pub struct CodeExchangeError {
    pub reason: &'static str,
    source: anyhow::Error,
}

impl std::fmt::Display for CodeExchangeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.reason)
    }
}

impl std::error::Error for CodeExchangeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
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
    let invalid_parameters = |source: ConnectionError| CodeExchangeError {
        reason: "invalid authorization parameters",
        source: source.into(),
    };
    let auth = OAuthParameters::deserialize(&parameters["auth"])
        .map_err(|_| invalid_parameters(unavailable()))?;
    let request =
        Request::code(&auth, material, redirect, code, verifier).map_err(invalid_parameters)?;
    let authority = parse_http_definition(parameters).map_err(|source| CodeExchangeError {
        reason: "invalid connection authority",
        source: source.into(),
    })?;
    let decision = crate::token_endpoint(
        &authority,
        request.token_authority,
        request.token_url,
        transport,
    )
    .await
    .map_err(|source| CodeExchangeError {
        reason: "token endpoint authority refused",
        source: source.into(),
    })?;
    let token = request
        .exchange(&Transport {
            http: transport,
            decision,
        })
        .await
        .map_err(|source| CodeExchangeError {
            reason: "invalid provider token response",
            source: source.into(),
        })?;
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
