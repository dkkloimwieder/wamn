//! The identity authority serves public keys, user login, and operator user management.

macro_rules! unavailable {
    ($($fields:tt)+) => {{
        tracing::warn!($($fields)+);
        $crate::unavailable()
    }};
}

use sqlx::Connection as _;
use sqlx::PgConnection as Client;
mod authentication_event;
pub mod cli;
#[cfg(test)]
mod database_recovery;
pub mod mail;
mod nats;
mod password;
mod session;
mod users;
mod workload;

use std::convert::Infallible;
use std::fmt;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tracing::Instrument as _;

use tokio_rustls::TlsAcceptor;
use wamn_identity::authentication_event::{ClientAddress, Event, Outcome};
use wamn_identity::identity::session_keys::{
    active_session_key_exists, initialize_session_key, session_jwks,
};
use wamn_identity::session_exchange::DEFAULT_KEY_ROTATION;
use wamn_identity_protocol::issuer::JWKS_PATH;
use wamn_identity_protocol::keys::SessionJwks;
use wamn_identity_protocol::nats::{REFRESH_ACCOUNT_PATH, REVOKE_DEVICE_PATH, SIGN_DEVICE_PATH};
use wamn_kubernetes_client::client::KubernetesApi;
use wamn_registry::platform_domain::PlatformDomain;

// Match the public-key client's total fetch bound. No retry or stale response
// is introduced when TLS, request headers, or the authoritative read stalls.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);
const HTTP_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
const REQUEST_LIMIT: u32 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Listener {
    General,
    Password,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IpSource {
    Socket,
    Forwarded,
}

fn client_address(
    listener: Listener,
    headers: &hyper::HeaderMap,
    peer: IpAddr,
) -> Option<(IpAddr, IpSource)> {
    if listener == Listener::Password
        && let Some(value) = headers.get_all("x-forwarded-for").iter().next_back()
    {
        let value = value.as_bytes().rsplit(|byte| *byte == b',').next()?;
        let address = std::str::from_utf8(value).ok()?.trim().parse().ok()?;
        return Some((address, IpSource::Forwarded));
    }
    Some((peer, IpSource::Socket))
}

/// Validated HTTPS issuer and database connection settings.
#[derive(Clone)]
pub struct IdentityConfig {
    issuer: String,
    nats: Option<nats::Settings>,
    connection: String,
    mail: Option<mail::MailConfig>,
}

impl IdentityConfig {
    /// Validate the HTTPS issuer and parse the database configuration before any socket opens.
    pub async fn new(issuer: &str, database_url: &str) -> Result<Self, IdentityServiceError> {
        let _ = wamn_postgres::identity(database_url)
            .await
            .map_err(|_| IdentityServiceError::new("identity database configuration refused"))?;
        let parsed =
            url::Url::parse(issuer).map_err(|_| IdentityServiceError::new("invalid issuer"))?;
        if parsed.scheme() != "https"
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || issuer.chars().any(char::is_whitespace)
        {
            return Err(IdentityServiceError::new("invalid issuer"));
        }
        let connection = database_url.to_owned();
        Ok(Self {
            issuer: issuer.to_owned(),
            nats: None,
            connection,
            mail: None,
        })
    }

    /// Enable invitation and password endpoints with explicit mail configuration.
    pub fn with_resend(mut self, mail: mail::ResendConfig, domain: PlatformDomain) -> Self {
        self.mail = Some(mail::MailConfig::Resend(mail, domain));
        self
    }

    /// Record local identity mail in a private file without a network sender.
    pub fn with_local_mail(mut self, path: std::path::PathBuf, domain: PlatformDomain) -> Self {
        self.mail = Some(mail::MailConfig::Local(path, domain));
        self
    }
}

/// Shared service state containing no exported private key material.
#[derive(Clone, Debug)]
pub struct IdentityService {
    inner: Arc<Inner>,
}

struct Inner {
    issuer: String,
    // Every held connection opens again with this connection string after Postgres
    // closes it, for example when the server restarts.
    connection: String,
    passwords: Option<password::State>,
    nats: Option<nats::State>,
    kubernetes: Option<KubernetesApi>,
    // Password, user management, and NATS signing share eight places per replica.
    request_permits: Arc<Semaphore>,
    event_permits: Arc<Semaphore>,
    pool: sqlx::PgPool,
    envelope: wamn_envelope::encryption::Envelope,
    database: Mutex<Option<Database>>,
}

// Cancellation must release the pool permit without waiting for another server reply.
struct RequestConnection(Option<sqlx::pool::PoolConnection<sqlx::Postgres>>);

impl RequestConnection {
    async fn acquire(pool: &sqlx::PgPool) -> Result<Self, sqlx::Error> {
        Ok(Self(Some(pool.acquire().await?)))
    }

    fn take_for_delivery(&mut self) -> Self {
        Self(self.0.take())
    }

    fn release(mut self) {
        if let Some(mut connection) = self.0.take() {
            // SQLx also pings on return, outside the acquire timeout.
            let returning = connection.return_to_pool();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(IO_TIMEOUT, returning).await;
            });
        }
    }
}

impl AsMut<Client> for RequestConnection {
    fn as_mut(&mut self) -> &mut Client {
        self.0.as_deref_mut().expect("request owns a connection")
    }
}

impl Drop for RequestConnection {
    fn drop(&mut self) {
        if let Some(connection) = self.0.take() {
            drop(connection.detach());
        }
    }
}

pub(crate) struct Database {
    pub(crate) client: Client,
    // Delivery may finish after its HTTP request times out. Keep the permit until
    // the direct workload connection closes.
    workload_permit: Option<OwnedSemaphorePermit>,
}

impl AsMut<Client> for Database {
    fn as_mut(&mut self) -> &mut Client {
        &mut self.client
    }
}

impl fmt::Debug for Database {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Database")
            .field("connected", &true)
            .finish_non_exhaustive()
    }
}

pub(crate) async fn connect(config: &IdentityConfig) -> Result<Database, IdentityServiceError> {
    connect_database(&config.connection).await
}

pub(crate) async fn connect_database(input: &str) -> Result<Database, IdentityServiceError> {
    let client = tokio::time::timeout(IO_TIMEOUT, wamn_postgres::connect(input))
        .await
        .map_err(|_| IdentityServiceError::new("identity database connection timed out"))?
        .map_err(|_| IdentityServiceError::new("identity database connection failed"))?;
    Ok(Database {
        client,
        workload_permit: None,
    })
}

impl Inner {
    async fn rotate_keys(&self) -> Result<(), IdentityServiceError> {
        tokio::time::timeout(IO_TIMEOUT, async {
            let mut database = connect_database(&self.connection).await?;
            wamn_identity::identity::session_keys::rotate_session_keys(
                &mut database.client,
                &self.issuer,
                DEFAULT_KEY_ROTATION,
                &self.envelope,
            )
            .await
            .map_err(|_| IdentityServiceError::new("rotate signing keys failed"))
        })
        .await
        .map_err(|_| IdentityServiceError::new("signing key rotation timed out"))?
    }

    /// Read the public keys. The connection stays out of its place until the read succeeds.
    async fn read_jwks(&self) -> Result<SessionJwks, ()> {
        let mut stored = self.database.lock().await;
        let mut database = if let Some(mut database) = stored.take()
            && database
                .client
                .ping()
                .await
                .inspect_err(|error| tracing::warn!(%error, "identity database ping failed"))
                .is_ok()
        {
            database
        } else {
            connect_database(&self.connection)
                .await
                .map_err(|error| tracing::warn!(%error))?
        };
        let keys = session_jwks(&mut database.client, &self.issuer)
            .await
            .map_err(|error| tracing::warn!(%error, "read public signing keys failed"))?;
        *stored = Some(database);
        Ok(keys)
    }
}

impl fmt::Debug for IdentityConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentityConfig")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

impl IdentityService {
    /// Connect with the configured issuer database login.
    pub async fn connect(
        config: IdentityConfig,
        envelope: wamn_envelope::encryption::Envelope,
    ) -> Result<Self, IdentityServiceError> {
        let mut database = wait_for_schema(&config).await?;
        initialize_session_key(&mut database.client, &config.issuer, &envelope)
            .await
            .map_err(|_| IdentityServiceError::new("initialize session signing key failed"))?;
        let kubernetes = std::env::var_os("KUBERNETES_SERVICE_HOST")
            .map(|_| KubernetesApi::in_cluster())
            .transpose()
            .map_err(|_| {
                IdentityServiceError::new("configure identity Kubernetes client failed")
            })?;
        let nats = nats::start(
            &mut database.client,
            &config.issuer,
            &envelope,
            kubernetes.as_ref(),
            config.nats,
        )
        .await?;
        let passwords = config.mail.map(password::State::new).transpose()?;
        let pool = wamn_postgres::pool(&config.connection, REQUEST_LIMIT)
            .await
            .map_err(|_| {
                IdentityServiceError::new("identity request pool configuration refused")
            })?;
        let inner = Arc::new(Inner {
            issuer: config.issuer,
            envelope,
            connection: config.connection,
            passwords,
            nats,
            kubernetes,
            request_permits: Arc::new(Semaphore::new(REQUEST_LIMIT as usize)),
            event_permits: Arc::new(Semaphore::new(authentication_event::PENDING_APPENDS)),
            pool,
            database: Mutex::new(Some(database)),
        });
        if inner.nats.is_some() {
            tokio::spawn(nats::refresh_accounts(Arc::downgrade(&inner)));
        }
        Ok(Self { inner })
    }

    async fn respond(
        &self,
        request: Request<Incoming>,
        peer: IpAddr,
        listener: Listener,
    ) -> Result<Response<Full<Bytes>>, Infallible> {
        let started = Instant::now();
        let method = [
            "GET", "POST", "PUT", "DELETE", "HEAD", "OPTIONS", "CONNECT", "PATCH", "TRACE",
        ]
        .into_iter()
        .find(|method| *method == request.method().as_str())
        .unwrap_or("unknown");
        let path = request.uri().path();
        let probe = path == "/readyz";
        let route = (probe
            || matches!(path, JWKS_PATH | "/users" | "/users/disable")
            || matches!(
                path,
                REFRESH_ACCOUNT_PATH | SIGN_DEVICE_PATH | REVOKE_DEVICE_PATH
            )
            || authentication_event::workload_event(path).is_some()
            || authentication_event::password_event(path).is_some())
        .then(|| path.to_owned());
        let route = route.as_deref().unwrap_or("unknown");
        let span = if probe {
            tracing::Span::none()
        } else {
            tracing::info_span!(
                "identity request",
                otel.kind = "server",
                http.request.method = method,
                http.route = route,
                http.response.status_code = tracing::field::Empty,
            )
        };
        async {
            let reply = self.handle(request, peer, listener).await?;
            let status = reply.status().as_u16();
            tracing::Span::current().record("http.response.status_code", status);
            if !probe || reply.status() != StatusCode::OK {
                let elapsed_ms = started.elapsed().as_millis();
                tracing::info!(method, route, status, elapsed_ms, "identity request");
            }
            Ok(reply)
        }
        .instrument(span)
        .await
    }

    async fn handle(
        &self,
        request: Request<Incoming>,
        peer: IpAddr,
        listener: Listener,
    ) -> Result<Response<Full<Bytes>>, Infallible> {
        let post = request.method() == Method::POST && request.uri().query().is_none();
        let event_type = (listener == Listener::Password && post)
            .then(|| authentication_event::password_event(request.uri().path()))
            .flatten();
        let Some((address, ip_source)) = client_address(listener, request.headers(), peer) else {
            if let Some(event_type) = event_type {
                let mut event = Event::new(event_type, ClientAddress::Socket(peer));
                event.outcome = Some(Outcome::RequestInvalid);
                authentication_event::finish(&self.inner, event);
            }
            return Ok(response(
                StatusCode::BAD_REQUEST,
                "application/json",
                b"{\"error\":\"invalid client address\"}".to_vec(),
            ));
        };
        let source = match ip_source {
            IpSource::Socket => ClientAddress::Socket(address),
            IpSource::Forwarded => ClientAddress::Forwarded { address, peer },
        };
        if listener == Listener::General
            && post
            && matches!(
                request.uri().path(),
                "/users"
                    | "/invitations"
                    | "/users/disable"
                    | wamn_identity_protocol::nats::ENSURE_ACCOUNT_PATH
                    | REFRESH_ACCOUNT_PATH
                    | SIGN_DEVICE_PATH
                    | REVOKE_DEVICE_PATH
                    | wamn_identity_protocol::nats::SIGN_USER_PATH
                    | wamn_identity_protocol::nats::SIGN_HOST_USER_PATH
            )
        {
            return Ok(users::respond(&self.inner, request, source).await);
        }
        if let Some(event_type) = event_type {
            let event = Event::new(event_type, source);
            if let Some(state) = &self.inner.passwords {
                return Ok(password::respond(&self.inner, state, request, event).await);
            }
            authentication_event::finish(&self.inner, event);
        }
        let response = if listener == Listener::Password
            || request.method() != Method::GET
            || request.uri().query().is_some()
        {
            response(StatusCode::NOT_FOUND, "text/plain", b"not found\n".to_vec())
        } else {
            let read = tokio::time::timeout(IO_TIMEOUT, self.inner.read_jwks());
            match request.uri().path() {
                "/readyz" => match read.await {
                    Ok(Ok(_)) => response(StatusCode::OK, "text/plain", b"ok\n".to_vec()),
                    Ok(Err(())) => unavailable(),
                    Err(_) => unavailable!(limit = ?IO_TIMEOUT, "readiness timed out"),
                },
                JWKS_PATH => match read.await {
                    Ok(Ok(keys)) => match serde_json::to_vec(&keys) {
                        Ok(bytes) => {
                            let mut response = response(StatusCode::OK, "application/json", bytes);
                            response.headers_mut().insert(
                                "cache-control",
                                format!(
                                    "public, max-age={}",
                                    wamn_identity::identity::session_keys::JWKS_CACHE_SECONDS
                                )
                                .parse()
                                .expect("constant cache policy"),
                            );
                            response
                                .headers_mut()
                                .insert("age", "0".parse().expect("constant origin age"));
                            response
                        }
                        Err(error) => unavailable!(%error, "encode JWKS failed"),
                    },
                    Ok(Err(())) => unavailable(),
                    Err(_) => unavailable!(limit = ?IO_TIMEOUT, "read JWKS timed out"),
                },
                _ => response(StatusCode::NOT_FOUND, "text/plain", b"not found\n".to_vec()),
            }
        };
        Ok(response)
    }
}

async fn wait_for_schema(config: &IdentityConfig) -> Result<Database, IdentityServiceError> {
    tokio::time::timeout(Duration::from_mins(5), async {
        loop {
            if let Ok(mut database) = connect(config).await
                && matches!(
                    tokio::time::timeout(
                        IO_TIMEOUT,
                        active_session_key_exists(&mut database.client, &config.issuer),
                    )
                    .await,
                    Ok(Ok(_))
                )
            {
                return database;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .map_err(|_| IdentityServiceError::new("wait for identity schema timed out"))
}

fn unavailable() -> Response<Full<Bytes>> {
    response(
        StatusCode::SERVICE_UNAVAILABLE,
        "application/json",
        b"{\"error\":\"identity unavailable\"}".to_vec(),
    )
}

fn refusal_response(status: StatusCode, error: impl serde::Serialize) -> Response<Full<Bytes>> {
    serde_json::to_vec(&wamn_identity_protocol::wire::RefusalBody { error }).map_or_else(
        |_| unavailable!("encode identity refusal failed"),
        |body| response(status, "application/json", body),
    )
}

fn response(
    status: StatusCode,
    content_type: &'static str,
    body: Vec<u8>,
) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("content-type", content_type)
        .header("cache-control", "no-store")
        .body(Full::new(Bytes::from(body)))
        .expect("constant HTTP response metadata")
}

/// Parse the serving TLS certificate and private key.
pub fn tls_config(
    certificate_pem: &[u8],
    private_key_pem: &[u8],
) -> Result<rustls::ServerConfig, IdentityServiceError> {
    let certificates = CertificateDer::pem_slice_iter(certificate_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| IdentityServiceError::new("identity TLS certificate refused"))?;
    let key = PrivateKeyDer::from_pem_slice(private_key_pem)
        .map_err(|_| IdentityServiceError::new("identity TLS private key refused"))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| IdentityServiceError::new("identity TLS versions refused"))?
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .map_err(|_| IdentityServiceError::new("identity TLS key pair refused"))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// Serve identity over HTTPS with a separate password listener for the trusted web proxy.
///
/// Only connections to `passwords` can supply a forwarded client address.
/// SIGTERM on Unix or Ctrl+C closes idle connections and drains active requests.
/// Dropping this future closes both listeners and their connections.
pub async fn serve(
    listener: TcpListener,
    passwords: TcpListener,
    service: IdentityService,
    tls: rustls::ServerConfig,
) -> Result<(), IdentityServiceError> {
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let mut connections = JoinSet::new();
    let shutdown = cli::shutdown();
    tokio::pin!(shutdown);
    let (stop, _) = tokio::sync::watch::channel(());
    let connection_permits = Arc::new(tokio::sync::Semaphore::new(128));
    loop {
        tokio::select! {
            biased;
            signal = &mut shutdown => {
                signal.map_err(|_| IdentityServiceError::new("identity shutdown signal failed"))?;
                break;
            }
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                result.map_err(connection_failed)?;
            }
            (accepted, listener) = async {
                tokio::select! {
                    accepted = listener.accept() => (accepted, Listener::General),
                    accepted = passwords.accept() => (accepted, Listener::Password),
                }
            } => {
                let (tcp, peer) = match accepted {
                    Ok(connection) => connection,
                    Err(error) => {
                        tracing::warn!(%error, "identity HTTPS accept failed");
                        tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                        continue;
                    }
                };
                let permit = Arc::clone(&connection_permits).try_acquire_owned().inspect_err(|error| {
                    tracing::warn!(%error, "identity HTTPS connection limit reached");
                });
                let Ok(permit) = permit else { continue; };
                let acceptor = acceptor.clone();
                let service = Arc::clone(&service.inner);
                let mut stopping = stop.subscribe();
                connections.spawn(async move {
                    let _permit = permit;
                    let handshake = tokio::select! {
                        _ = stopping.changed() => return,
                        result = tokio::time::timeout(IO_TIMEOUT, acceptor.accept(tcp)) => result,
                    };
                    let tls = match handshake {
                        Ok(Ok(tls)) => tls,
                        Ok(Err(error)) => {
                            if matches!(error.kind(), ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset) {
                                tracing::debug!(%error, "identity TLS accept failed");
                            } else {
                                tracing::warn!(%error, "identity TLS accept failed");
                            }
                            return;
                        }
                        Err(error) => {
                            tracing::warn!(%error, limit = ?IO_TIMEOUT, "identity TLS accept timed out");
                            return;
                        }
                    };
                    let handler = service_fn(move |request| {
                        let service = IdentityService { inner: Arc::clone(&service) };
                        async move { service.respond(request, peer.ip(), listener).await }
                    });
                    serve_http(tls, handler, stopping).await;
                });
            }
        }
    }
    drop((listener, passwords, stop));
    let drain = async {
        while let Some(result) = connections.join_next().await {
            result.map_err(connection_failed)?;
        }
        Ok(())
    };
    if let Ok(result) = tokio::time::timeout(HTTP_DRAIN_TIMEOUT, drain).await {
        result
    } else {
        tracing::warn!("identity HTTPS drain timed out");
        Ok(())
    }
}

fn connection_failed(_: tokio::task::JoinError) -> IdentityServiceError {
    IdentityServiceError::new("identity HTTPS connection task failed")
}

async fn serve_http(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    handler: impl hyper::service::Service<
        Request<Incoming>,
        Response = Response<Full<Bytes>>,
        Error = Infallible,
    >,
    mut stopping: tokio::sync::watch::Receiver<()>,
) {
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(IO_TIMEOUT)
        .serve_connection(TokioIo::new(stream), handler);
    tokio::pin!(connection);
    let result = tokio::select! {
        biased;
        _ = stopping.changed() => {
            connection.as_mut().graceful_shutdown();
            connection.await
        }
        result = &mut connection => result,
    };
    if let Err(error) = result {
        tracing::warn!(%error, "serve identity HTTPS connection failed");
    }
}

/// Fixed diagnostic text that cannot carry URLs, keys, or database error detail.
#[derive(Debug)]
pub struct IdentityServiceError {
    context: &'static str,
}

impl IdentityServiceError {
    pub(crate) fn new(context: &'static str) -> Self {
        Self { context }
    }
}

impl fmt::Display for IdentityServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.context)
    }
}

impl std::error::Error for IdentityServiceError {}

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inner")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::{Notify, watch};

    #[tokio::test(start_paused = true)]
    async fn shutdown_closes_idle_http_and_finishes_active_requests() {
        for active in [false, true] {
            let (stop, stopping) = watch::channel(());
            let started = Notify::new();
            let handler = service_fn(|_| {
                let mut shutdown = stopping.clone();
                let started = &started;
                async move {
                    if active {
                        started.notify_one();
                        let _ = shutdown.changed().await;
                    }
                    Ok(Response::new(Full::new(Bytes::new())))
                }
            });
            let (client, server) = tokio::io::duplex(4096);
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(client))
                    .await
                    .unwrap();
            tokio::spawn(connection);
            let server = serve_http(server, handler, stop.subscribe());
            let request = sender.send_request(Request::new(Full::new(Bytes::new())));
            let client = async {
                if active {
                    started.notified().await;
                    drop(stop);
                    assert!(request.await.unwrap().status().is_success());
                } else {
                    assert!(request.await.unwrap().status().is_success());
                    assert!(!sender.is_closed());
                    drop(stop);
                }
            };
            tokio::time::timeout(HTTP_DRAIN_TIMEOUT, async { tokio::join!(server, client) })
                .await
                .expect("the connection must close before the drain limit");
        }
    }
}
