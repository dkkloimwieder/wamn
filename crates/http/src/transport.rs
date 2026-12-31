//! Pinned HTTP transport with response collection.

use std::{
    error::Error as StdError,
    fmt,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::http::uri::Authority;
use hyper::{HeaderMap, Request, Response, Uri, header};
use hyper_util::{
    client::legacy::{
        Client,
        connect::{Connected, Connection},
    },
    rt::{TokioIo, TokioTimer},
};
use rustls::pki_types::ServerName;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    time::{Instant, timeout_at},
};
use tokio_rustls::TlsConnector;
use tower_service::Service;

use wamn_app::InvocationLifetime;
use wamn_app::MAX_HOST_CALL_DURATION as REQUEST_TIMEOUT;
use wamn_authority::connection_authority::{
    AuthorityDecision, HostPolicy, HttpScheme, TlsIdentity,
};
use wamn_connection::bound_http::Target as ConnectionTarget;

use super::network_policy;

// These limits apply across bindings and credential generations.
pub(crate) const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_HEADER_BYTES: usize = 32 * 1024;
pub const MAX_HEADERS: usize = 100;

type BoxError = Box<dyn StdError + Send + Sync>;

/// Leave time for the guest to receive a timeout before its invocation ends.
pub fn call_deadline(invocation: Option<&dyn InvocationLifetime>) -> Instant {
    const INVOCATION_MARGIN: Duration = Duration::from_secs(1);
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    invocation.map_or(deadline, |execution| {
        deadline.min(Instant::from_std(execution.deadline()) - INVOCATION_MARGIN)
    })
}

#[derive(Clone)]
pub struct HttpTransport {
    inner: Arc<Inner>,
    invocation: Option<Arc<dyn InvocationLifetime>>,
    // One invocation-scoped transport covers DNS, OAuth and the destination request.
    cancelled: OnceLock<()>,
    addresses: ConnectionTarget,
    host_policy: Option<&'static dyn HostPolicy>,
}

impl fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpTransport").finish_non_exhaustive()
    }
}

struct Inner {
    tls: Arc<rustls::ClientConfig>,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Target {
    authority: Box<str>,
    peer: SocketAddr,
    tls_name: Option<Box<str>>,
}

// Copy the connector's state back even when the caller drops the send future.
struct DispatchOnDrop<'a> {
    dispatched: &'a mut bool,
    life: Arc<ClientLife>,
}

impl Drop for DispatchOnDrop<'_> {
    fn drop(&mut self) {
        *self.dispatched = self.life.connected.load(Ordering::Relaxed);
    }
}

struct ClientLife {
    connected: AtomicBool,
    execution: Option<Arc<dyn InvocationLifetime>>,
}

impl HttpTransport {
    /// Uses the platform trust verifier and HTTP/2 or HTTP/1.1 TLS negotiation.
    ///
    /// # Errors
    /// Returns an error if the platform TLS verifier cannot initialize.
    pub fn new() -> anyhow::Result<Self> {
        let tls = wamn_http_client::platform_tls()?;
        Ok(Self::from_tls(tls, ConnectionTarget::Cloud))
    }

    pub(crate) fn host_policy(&self) -> Option<&'static dyn HostPolicy> {
        self.host_policy
    }

    /// Use the supplied trust roots and target address policy.
    pub fn from_tls(mut tls: rustls::ClientConfig, addresses: ConnectionTarget) -> Self {
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Self {
            inner: Arc::new(Inner { tls: Arc::new(tls) }),
            invocation: None,
            cancelled: OnceLock::new(),
            addresses,
            host_policy: None,
        }
    }

    /// Scope the transport to one invocation of a connection on a target type.
    pub(crate) fn for_invocation(
        &self,
        execution: &Arc<dyn InvocationLifetime>,
        addresses: ConnectionTarget,
        host_policy: &'static dyn HostPolicy,
    ) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            invocation: Some(Arc::clone(execution)),
            cancelled: OnceLock::new(),
            addresses,
            host_policy: Some(host_policy),
        }
    }

    /// The address rule this transport sends under.
    pub(crate) fn addresses(&self) -> ConnectionTarget {
        self.addresses
    }

    pub(crate) fn deadline(&self) -> Instant {
        call_deadline(self.invocation.as_deref())
    }

    pub(crate) async fn cancelled(&self) {
        let Some(execution) = &self.invocation else {
            return std::future::pending().await;
        };
        execution.cancelled().await;
        let _ = self.cancelled.set(());
    }

    pub(crate) fn was_cancelled(&self) -> bool {
        self.cancelled.get().is_some()
    }

    /// Send once without retaining a client or acquiring connection identity.
    pub(crate) async fn send_once(
        &self,
        decision: &AuthorityDecision,
        request: Request<Bytes>,
    ) -> Result<Response<Vec<u8>>, TransportError> {
        let mut response = None;
        self.send_into(decision, request, None, |parts| {
            response
                .insert(Response::from_parts(parts, Vec::new()))
                .body_mut()
        })
        .await?;
        Ok(response.expect("a completed HTTP response has a head"))
    }

    /// Deliver the head before reading frames into the caller's response buffer.
    pub(crate) async fn send_into<'a>(
        &self,
        decision: &AuthorityDecision,
        mut request: Request<Bytes>,
        dispatched: Option<&mut bool>,
        head: impl FnOnce(hyper::http::response::Parts) -> &'a mut Vec<u8>,
    ) -> Result<(), TransportError> {
        let deadline = self.deadline();
        let target = target(decision, request.uri(), self.addresses)?;
        if request.body().len() > MAX_BODY_BYTES {
            return Err(input("HTTP request body limit exceeded"));
        }
        let length = header::HeaderValue::from(request.body().len());
        request.headers_mut().insert(header::CONTENT_LENGTH, length);
        // Reserve space for Host. Hyper adds it from the checked URI only for HTTP/1.
        let host_budget = (1, "Host: \r\n".len() + decision.host_header.len());
        header_budget(request.headers(), host_budget, Phase::BeforeDispatch)?;
        let life = Arc::new(ClientLife {
            connected: AtomicBool::new(false),
            execution: self.invocation.as_ref().map(Arc::clone),
        });
        let _dispatch = dispatched.map(|dispatched| DispatchOnDrop {
            dispatched,
            life: Arc::clone(&life),
        });
        let endpoint = PinnedConnector {
            target,
            tls: Arc::clone(&self.inner.tls),
            life: Arc::clone(&life),
        };
        let http = Client::builder(ClientExecutor { life })
            .pool_max_idle_per_host(0)
            .timer(TokioTimer::new())
            .retry_canceled_requests(false)
            .http1_max_buf_size(MAX_HEADER_BYTES)
            .http1_max_headers(MAX_HEADERS)
            .http2_max_header_list_size(
                u32::try_from(MAX_HEADER_BYTES).expect("32 KiB header limit fits u32"),
            )
            .build(endpoint);
        let request = request.map(Full::new);
        let mut phase = Phase::AwaitingHead;
        let send = timeout_at(deadline, async {
            let response = http.request(request).await.map_err(head_error)?;
            phase = Phase::ResponseBody;
            let (parts, body) = response.into_parts();
            let budget = header_budget(&parts.headers, (0, 0), phase);
            let bytes = head(parts);
            let mut budget = budget?;
            let mut body = Limited::new(body, MAX_BODY_BYTES);
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(|error| {
                    TransportError::new(ErrorType::Transport, phase, "HTTP response body lost")
                        .with_source(error)
                })?;
                if let Some(data) = frame.data_ref() {
                    bytes.extend_from_slice(data);
                }
                if let Some(trailers) = frame.trailers_ref() {
                    budget = header_budget(trailers, budget, phase)?;
                }
            }
            Ok(())
        });
        let result = tokio::select! {
            biased;
            () = self.cancelled() => None,
            result = send => Some(result),
        };
        match result {
            Some(Ok(result)) => result,
            None => Err(self.interrupted(phase)),
            Some(Err(error)) => Err(TransportError::new(
                ErrorType::Timeout,
                phase,
                "HTTP transport deadline exceeded",
            )
            .with_source(error)),
        }
    }

    fn interrupted(&self, phase: Phase) -> TransportError {
        let expired = self
            .invocation
            .as_ref()
            .is_some_and(|execution| Instant::now() >= Instant::from_std(execution.deadline()));
        TransportError::new(
            if expired {
                ErrorType::Timeout
            } else {
                ErrorType::Transport
            },
            phase,
            "HTTP request ended",
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    BeforeDispatch,
    AwaitingHead,
    ResponseBody,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ErrorType {
    Input,
    Limit,
    Timeout,
    Transport,
}

pub(crate) struct TransportError {
    type_: ErrorType,
    phase: Phase,
    detail: &'static str,
    source: Option<BoxError>,
}

impl TransportError {
    fn new(type_: ErrorType, phase: Phase, detail: &'static str) -> Self {
        Self {
            type_,
            phase,
            detail,
            source: None,
        }
    }

    fn with_source(mut self, source: impl Into<BoxError>) -> Self {
        self.source = Some(source.into());
        self
    }

    pub(crate) fn is_before_dispatch(&self) -> bool {
        self.phase == Phase::BeforeDispatch
    }

    pub(crate) fn is_response_lost(&self) -> bool {
        self.phase == Phase::ResponseBody
    }

    pub(crate) fn is_timeout(&self) -> bool {
        self.deadline_exceeded() && !self.is_response_lost()
    }

    pub(crate) fn deadline_exceeded(&self) -> bool {
        self.type_ == ErrorType::Timeout
    }
}

impl fmt::Debug for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransportError")
            .field("type", &self.type_)
            .field("phase", &self.phase)
            .field("detail", &self.detail)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.detail)
    }
}

impl StdError for TransportError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

fn input(detail: &'static str) -> TransportError {
    TransportError::new(ErrorType::Input, Phase::BeforeDispatch, detail)
}

fn head_error(error: hyper_util::client::legacy::Error) -> TransportError {
    let mut phase = Phase::AwaitingHead;
    let mut type_ = ErrorType::Transport;
    let mut source: Option<&(dyn StdError + 'static)> = Some(&error);
    while let Some(current) = source {
        if let Some(transport) = current.downcast_ref::<TransportError>() {
            if transport.is_before_dispatch() {
                phase = Phase::BeforeDispatch;
            }
            if transport.is_timeout() {
                type_ = ErrorType::Timeout;
            }
        }
        source = current.source();
    }
    TransportError::new(type_, phase, "HTTP request failed").with_source(error)
}

fn target(
    decision: &AuthorityDecision,
    uri: &Uri,
    addresses: ConnectionTarget,
) -> Result<Target, TransportError> {
    let origin = &decision.transport;
    if !network_policy::allows(addresses, origin.address) {
        return Err(input("HTTP destination address denied"));
    }
    let logical_uri: Uri = decision
        .logical_url
        .parse()
        .map_err(|error| input("Invalid HTTP logical URL").with_source(error))?;
    if uri != &logical_uri {
        return Err(input("HTTP request does not match its authority decision"));
    }
    let (scheme, tls_name) = match (decision.logical_authority.scheme(), &origin.tls_identity) {
        (HttpScheme::Http, None) => ("http", None),
        (HttpScheme::Https, Some(TlsIdentity::Dns(name)))
            if name.as_ref() == decision.logical_authority.host() =>
        {
            ("https", Some(name.clone()))
        }
        (HttpScheme::Https, Some(TlsIdentity::Ip(ip)))
            if ip.to_string() == decision.logical_authority.host() =>
        {
            ("https", Some(decision.logical_authority.host().into()))
        }
        _ => return Err(input("HTTP TLS identity does not match its authority")),
    };
    if uri.scheme_str() != Some(scheme)
        || uri.authority().map(Authority::as_str) != Some(decision.host_header.as_ref())
        || decision.host_header.as_ref() != decision.logical_authority.http_authority()
    {
        return Err(input("HTTP logical authority is inconsistent"));
    }
    Ok(Target {
        authority: format!("{scheme}://{}", decision.host_header).into(),
        peer: origin.address,
        tls_name,
    })
}

fn header_budget(
    headers: &HeaderMap,
    (mut count, mut bytes): (usize, usize),
    phase: Phase,
) -> Result<(usize, usize), TransportError> {
    for (name, value) in headers {
        count += 1;
        bytes = bytes
            .saturating_add(name.as_str().len())
            .saturating_add(value.as_bytes().len())
            .saturating_add(4);
        if count > MAX_HEADERS || bytes > MAX_HEADER_BYTES {
            return Err(TransportError::new(
                ErrorType::Limit,
                phase,
                "HTTP header limit exceeded",
            ));
        }
    }
    Ok((count, bytes))
}

#[derive(Clone)]
struct ClientExecutor {
    life: Arc<ClientLife>,
}

impl<F> hyper::rt::Executor<F> for ClientExecutor
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, future: F) {
        let life = Arc::clone(&self.life);
        tokio::spawn(async move {
            if let Some(execution) = &life.execution {
                tokio::select! {
                    biased;
                    () = execution.cancelled() => {},
                    _ = future => {},
                }
            } else {
                future.await;
            }
        });
    }
}

#[derive(Clone)]
struct PinnedConnector {
    target: Target,
    tls: Arc<rustls::ClientConfig>,
    life: Arc<ClientLife>,
}

impl Service<Uri> for PinnedConnector {
    type Response = SocketIo;
    type Error = TransportError;
    type Future = Pin<Box<dyn Future<Output = Result<SocketIo, TransportError>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let connector = self.clone();
        Box::pin(async move {
            let authority = format!(
                "{}://{}",
                uri.scheme_str().unwrap_or_default(),
                uri.authority().map_or_default(Authority::as_str)
            );
            if authority != connector.target.authority.as_ref() {
                return Err(input("HTTP connector authority mismatch"));
            }
            // Hyper can retain a connecting future. Its deadline still belongs to the invocation.
            let deadline = connector
                .life
                .execution
                .as_ref()
                .map_or(Instant::now() + REQUEST_TIMEOUT, |execution| {
                    Instant::from_std(execution.deadline())
                });
            let connected = timeout_at(deadline, async {
                let tcp = TcpStream::connect(connector.target.peer)
                    .await
                    .map_err(|error| {
                        TransportError::new(
                            ErrorType::Transport,
                            Phase::AwaitingHead,
                            "HTTP connect failed",
                        )
                        .with_source(error)
                    })?;
                let peer = tcp.peer_addr().map_err(|error| {
                    TransportError::new(
                        ErrorType::Transport,
                        Phase::AwaitingHead,
                        "HTTP peer unavailable",
                    )
                    .with_source(error)
                })?;
                if peer != connector.target.peer {
                    return Err(input("HTTP connected peer differs from the approved peer"));
                }
                let (stream, http2) = if let Some(name) = &connector.target.tls_name {
                    let name = ServerName::try_from(name.to_string())
                        .map_err(|error| input("Invalid HTTP TLS name").with_source(error))?;
                    let tls = TlsConnector::from(Arc::clone(&connector.tls))
                        .connect(name, tcp)
                        .await
                        .map_err(|error| {
                            TransportError::new(
                                ErrorType::Transport,
                                Phase::AwaitingHead,
                                "HTTP TLS failed",
                            )
                            .with_source(error)
                        })?;
                    let http2 = tls.get_ref().1.alpn_protocol() == Some(b"h2".as_slice());
                    (Stream::Tls(Box::new(tls)), http2)
                } else {
                    (Stream::Plain(tcp), false)
                };
                connector.life.connected.store(true, Ordering::Relaxed);
                Ok(SocketIo {
                    io: TokioIo::new(stream),
                    http2,
                    peer,
                    _life: connector.life,
                })
            })
            .await;
            connected.map_err(|error| {
                TransportError::new(
                    ErrorType::Timeout,
                    Phase::AwaitingHead,
                    "HTTP connect deadline exceeded",
                )
                .with_source(error)
            })?
        })
    }
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Tls(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Tls(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

struct SocketIo {
    io: TokioIo<Stream>,
    http2: bool,
    peer: SocketAddr,
    _life: Arc<ClientLife>,
}

impl hyper::rt::Read for SocketIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: hyper::rt::ReadBufCursor<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_read(cx, buf)
    }
}

impl hyper::rt::Write for SocketIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

impl Connection for SocketIo {
    fn connected(&self) -> Connected {
        let connected = Connected::new().extra(self.peer);
        if self.http2 {
            connected.negotiated_h2()
        } else {
            connected
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn transport_deadline_precedes_invocation_by_one_second() {
        let end = Instant::now() + Duration::from_secs(10);
        let mut transport = HttpTransport::new().unwrap();
        transport.invocation = Some(Arc::new(
            wamn_engine::invocation_scope::InvocationExecution::new(end),
        ));
        assert_eq!(transport.deadline(), end - Duration::from_secs(1));
    }
}
