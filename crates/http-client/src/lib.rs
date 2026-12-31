//! Shared Hyper transport, TLS trust, request deadlines and response bodies.

use std::error::Error as StdError;
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode, header};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::{
    Client,
    connect::{HttpConnector, capture_connection},
};
use hyper_util::rt::{TokioExecutor, TokioTimer};
use rustls::pki_types::{CertificateDer, pem::PemObject as _};
use tokio::time::{Instant, timeout_at};
use url::Url;

/// The URL schemes a TLS connector accepts.
#[derive(Clone, Copy, Debug)]
pub enum Schemes {
    /// Accept HTTPS endpoints only.
    HttpsOnly,
    /// Accept both HTTP and HTTPS endpoints.
    HttpAndHttps,
}

/// The HTTP protocols a TLS connector negotiates.
#[derive(Clone, Copy, Debug)]
pub enum Protocols {
    /// Negotiate HTTP/1 only.
    Http1,
    /// Negotiate HTTP/1 and HTTP/2.
    Http1AndHttp2,
}

/// Wrap a TCP connector with the caller's TLS trust and protocol policy.
///
/// # Panics
/// Panics if `tls` already contains ALPN protocols.
pub fn tls_connector<R>(
    tls: rustls::ClientConfig,
    mut http: HttpConnector<R>,
    schemes: Schemes,
    protocols: Protocols,
) -> HttpsConnector<HttpConnector<R>> {
    http.enforce_http(false);
    let builder = HttpsConnectorBuilder::new().with_tls_config(tls);
    let builder = match schemes {
        Schemes::HttpsOnly => builder.https_only(),
        Schemes::HttpAndHttps => builder.https_or_http(),
    }
    .enable_http1();
    match protocols {
        Protocols::Http1 => builder.wrap_connector(http),
        Protocols::Http1AndHttp2 => builder.enable_http2().wrap_connector(http),
    }
}

type Transport = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;
type BoxError = Box<dyn StdError + Send + Sync>;

/// A shared Hyper client, with trust and connection policy fixed at construction.
#[derive(Debug)]
pub struct HttpClient(Arc<ClientState>);

#[derive(Debug)]
struct ClientState {
    transport: Transport,
    timeout: Duration,
    https_only: bool,
}

impl Clone for HttpClient {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// Configuration for callers that need their own trust or connection policy.
pub struct HttpClientBuilder {
    tls: Option<rustls::ClientConfig>,
    timeout: Duration,
    https_only: bool,
    idle_per_host: Option<usize>,
    idle_timeout: Option<Duration>,
}

impl fmt::Debug for HttpClientBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClientBuilder").finish_non_exhaustive()
    }
}

/// The platform verifier shared by trusted endpoints and pinned connection calls.
pub fn platform_tls() -> anyhow::Result<rustls::ClientConfig> {
    let provider = rustls::crypto::CryptoProvider::get_default().map_or_else(
        || Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
        Arc::clone,
    );
    let verifier = rustls_platform_verifier::Verifier::new_with_extra_roots(
        Vec::new(),
        Arc::clone(&provider),
    )?;
    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}

/// A PEM bundle that contains no certificates.
#[derive(Debug)]
pub struct EmptyTrustBundle;

impl fmt::Display for EmptyTrustBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HTTPS trust bundle is empty")
    }
}

impl StdError for EmptyTrustBundle {}

/// A failure while setting up TLS with the decoded certificates.
#[derive(Debug)]
pub struct TrustConfigurationError(rustls::Error);

impl fmt::Display for TrustConfigurationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl StdError for TrustConfigurationError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.0)
    }
}

fn certificates(pem: &[u8]) -> anyhow::Result<Vec<CertificateDer<'static>>> {
    let roots = CertificateDer::pem_slice_iter(pem).collect::<Result<Vec<_>, _>>()?;
    anyhow::ensure!(!roots.is_empty(), EmptyTrustBundle);
    Ok(roots)
}

impl HttpClientBuilder {
    /// Refuse plaintext endpoints when enabled.
    pub fn https_only(mut self, https_only: bool) -> Self {
        self.https_only = https_only;
        self
    }

    /// Replace ambient trust with a nonempty PEM bundle.
    pub fn roots(mut self, pem: &[u8]) -> anyhow::Result<Self> {
        let mut roots = rustls::RootCertStore::empty();
        for certificate in certificates(pem)? {
            roots.add(certificate).map_err(TrustConfigurationError)?;
        }
        let provider = rustls::crypto::CryptoProvider::get_default().map_or_else(
            || Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
            Arc::clone,
        );
        self.tls = Some(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(TrustConfigurationError)?
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        Ok(self)
    }

    /// Construct a client. Proxy configuration is never read from the environment.
    pub fn build(self) -> anyhow::Result<HttpClient> {
        let tls = self.tls.map_or_else(platform_tls, Ok)?;
        let connector = tls_connector(
            tls,
            HttpConnector::new(),
            Schemes::HttpAndHttps,
            Protocols::Http1AndHttp2,
        );
        let mut builder = Client::builder(TokioExecutor::new());
        builder
            .timer(TokioTimer::new())
            .pool_timer(TokioTimer::new())
            .retry_canceled_requests(false);
        if let Some(timeout) = self.idle_timeout {
            builder.pool_idle_timeout(timeout);
        }
        if let Some(count) = self.idle_per_host {
            builder.pool_max_idle_per_host(count);
        }
        let transport = builder.build(connector);
        Ok(HttpClient(Arc::new(ClientState {
            transport,
            timeout: self.timeout,
            https_only: self.https_only,
        })))
    }
}

impl HttpClient {
    fn platform_builder() -> HttpClientBuilder {
        HttpClientBuilder {
            idle_per_host: Some(2),
            idle_timeout: Some(Duration::from_secs(30)),
            ..Self::builder(Duration::from_secs(30))
        }
    }

    /// Configure a client for an endpoint's trust and connection policy.
    /// The timeout covers both dispatch and response body reads.
    pub fn builder(timeout: Duration) -> HttpClientBuilder {
        HttpClientBuilder {
            tls: None,
            timeout,
            https_only: false,
            idle_per_host: None,
            idle_timeout: None,
        }
    }

    /// Reuse the process client with a 30-second timeout for prepared requests.
    pub fn shared() -> anyhow::Result<Self> {
        static CLIENT: OnceLock<HttpClient> = OnceLock::new();
        if let Some(client) = CLIENT.get() {
            return Ok(client.clone());
        }
        let client = Self::platform_builder().build()?;
        Ok(CLIENT.get_or_init(|| client).clone())
    }

    pub async fn send(
        &self,
        request: Request<Bytes>,
        timeout: Duration,
        body_limit: usize,
    ) -> anyhow::Result<Response<Bytes>> {
        let deadline = Instant::now() + timeout;
        let response = self.send_head(request, deadline).await?;
        let (parts, body) = response.into_parts();
        let bytes = HttpResponse {
            parts,
            body,
            deadline,
        }
        .collect(body_limit)
        .await?;
        Ok(Response::from_parts(bytes.0, bytes.1))
    }

    /// Prepare a POST request.
    pub fn post(&self, url: impl AsRef<str>) -> HttpRequest {
        self.request(hyper::Method::POST, url)
    }

    /// Prepare a request. Invalid URLs and headers fail before dispatch.
    pub fn request(&self, method: hyper::Method, url: impl AsRef<str>) -> HttpRequest {
        let request = Url::parse(url.as_ref())
            .map_err(|_| HttpError::input())
            .and_then(|mut url| {
                if !matches!(url.scheme(), "http" | "https")
                    || url.host_str().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    return Err(HttpError::input());
                }
                url.set_fragment(None);
                let request = Request::builder()
                    .method(method)
                    .uri(url.as_str())
                    .body(Bytes::new())
                    .map_err(|_| HttpError::input())?;
                Ok(request)
            });
        HttpRequest {
            client: self.clone(),
            request,
        }
    }

    async fn send_head(
        &self,
        mut request: Request<Bytes>,
        deadline: Instant,
    ) -> Result<Response<Incoming>, HttpError> {
        if self.0.https_only && request.uri().scheme_str() != Some("https") {
            return Err(HttpError::input());
        }
        let connection = capture_connection(&mut request);
        timeout_at(deadline, self.0.transport.request(request.map(Full::new)))
            .await
            .map_err(|source| {
                let step = if connection.connection_metadata().is_some() {
                    "waiting for response headers"
                } else {
                    "connecting (DNS, TCP, or TLS)"
                };
                HttpError::new(ErrorType::Timeout(step), source)
            })?
            .map_err(|source| {
                HttpError::new(
                    if source.is_connect() {
                        ErrorType::Connect
                    } else {
                        ErrorType::Transport
                    },
                    source,
                )
            })
    }
}

/// One prepared HTTP request.
pub struct HttpRequest {
    client: HttpClient,
    request: Result<Request<Bytes>, HttpError>,
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest").finish_non_exhaustive()
    }
}

impl HttpRequest {
    /// Add a request header.
    pub fn header<K, V>(mut self, name: K, value: V) -> Self
    where
        header::HeaderName: TryFrom<K>,
        header::HeaderValue: TryFrom<V>,
    {
        self.request = self.request.and_then(|mut request| {
            request.headers_mut().append(
                header::HeaderName::try_from(name).map_err(|_| HttpError::input())?,
                header::HeaderValue::try_from(value).map_err(|_| HttpError::input())?,
            );
            Ok(request)
        });
        self
    }

    /// Add a bearer credential without recording it in diagnostics.
    pub fn bearer_auth(self, token: impl fmt::Display) -> Self {
        self.header(header::AUTHORIZATION, format!("Bearer {token}"))
    }

    /// Set the request body.
    pub fn body(mut self, body: impl Into<Bytes>) -> Self {
        if let Ok(request) = &mut self.request {
            *request.body_mut() = body.into();
        }
        self
    }

    /// Encode JSON and set its media type.
    pub fn json(mut self, value: &(impl serde::Serialize + ?Sized)) -> Self {
        self.request = self.request.and_then(|mut request| {
            *request.body_mut() = serde_json::to_vec(value)
                .map_err(|_| HttpError::input())?
                .into();
            request
                .headers_mut()
                .entry(header::CONTENT_TYPE)
                .or_insert(header::HeaderValue::from_static("application/json"));
            Ok(request)
        });
        self
    }

    /// Send once and return the first response. The deadline also covers body reads.
    pub async fn send(self) -> Result<HttpResponse, HttpError> {
        let mut request = self.request?;
        request
            .headers_mut()
            .entry(header::ACCEPT)
            .or_insert(header::HeaderValue::from_static("*/*"));
        let deadline = Instant::now() + self.client.0.timeout;
        let (parts, body) = self.client.send_head(request, deadline).await?.into_parts();
        Ok(HttpResponse {
            parts,
            body,
            deadline,
        })
    }
}

/// A response whose body reads retain the request deadline.
pub struct HttpResponse {
    parts: hyper::http::response::Parts,
    body: Incoming,
    deadline: Instant,
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.parts.status)
            .finish_non_exhaustive()
    }
}

impl HttpResponse {
    /// The HTTP response status.
    pub fn status(&self) -> StatusCode {
        self.parts.status
    }
    /// The HTTP response headers.
    pub fn headers(&self) -> &header::HeaderMap {
        &self.parts.headers
    }
    /// The declared body length, when present.
    pub fn content_length(&self) -> Option<u64> {
        self.headers()
            .get(header::CONTENT_LENGTH)?
            .to_str()
            .ok()?
            .parse()
            .ok()
    }
    /// Read the next data frame within the original deadline.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, HttpError> {
        loop {
            match read_body_within(self.deadline, self.body.frame()).await? {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        return Ok(Some(data));
                    }
                }
                Some(Err(source)) => return Err(HttpError::new(ErrorType::Body, source)),
                None => return Ok(None),
            }
        }
    }

    /// Read the response body within the request deadline and byte limit.
    pub async fn bytes(self, limit: usize) -> Result<Bytes, HttpError> {
        let (_, body) = self.collect(limit).await?;
        Ok(body)
    }

    async fn collect(
        self,
        limit: usize,
    ) -> Result<(hyper::http::response::Parts, Bytes), HttpError> {
        if self
            .content_length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(HttpError::new(
                ErrorType::Body,
                std::io::Error::other("HTTP response body limit exceeded"),
            ));
        }
        let body = read_body_within(self.deadline, Limited::new(self.body, limit).collect())
            .await?
            .map_err(|source| HttpError::new(ErrorType::Body, source))?
            .to_bytes();
        Ok((self.parts, body))
    }
}

#[derive(Clone, Copy, Debug)]
enum ErrorType {
    Input,
    Connect,
    Transport,
    Timeout(&'static str),
    Body,
}

/// A typed HTTP failure. Diagnostics never retain request URLs or credentials.
#[derive(Debug)]
pub struct HttpError {
    type_: ErrorType,
    source: Option<BoxError>,
}

impl HttpError {
    /// Whether the connection failed, broke or timed out.
    ///
    /// Input errors, malformed responses and size limits are not transport failures.
    pub fn is_transport_failure(&self) -> bool {
        match self.type_ {
            ErrorType::Connect | ErrorType::Timeout(_) => true,
            ErrorType::Transport => {
                let mut source = std::error::Error::source(self);
                while let Some(error) = source {
                    if error
                        .downcast_ref::<hyper::Error>()
                        .is_some_and(hyper::Error::is_parse)
                    {
                        return false;
                    }
                    source = error.source();
                }
                true
            }
            ErrorType::Body => self
                .source
                .as_ref()
                .is_some_and(|source| source.is::<hyper::Error>()),
            ErrorType::Input => false,
        }
    }

    fn new(type_: ErrorType, source: impl Into<BoxError>) -> Self {
        Self {
            type_,
            source: Some(source.into()),
        }
    }
    fn input() -> Self {
        Self {
            type_: ErrorType::Input,
            source: None,
        }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.type_ {
            ErrorType::Timeout(step) => write!(f, "HTTP timed out while {step}"),
            type_ => write!(f, "HTTP {type_:?} failure"),
        }
    }
}
impl StdError for HttpError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

async fn read_body_within<T>(
    deadline: Instant,
    future: impl Future<Output = T>,
) -> Result<T, HttpError> {
    timeout_at(deadline, future)
        .await
        .map_err(|source| HttpError::new(ErrorType::Timeout("reading the response body"), source))
}
