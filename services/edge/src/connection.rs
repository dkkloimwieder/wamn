//! Component connections on the edge.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::header::{AUTHORIZATION, CONTENT_LENGTH, HOST, HeaderMap, HeaderName, HeaderValue};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::{TokioExecutor, TokioTimer};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use tokio::time::{Instant, timeout_at};
use wamn_authority::connection_authority::{HttpScheme, bound_http_target};
use wamn_authority::normalize_portable_http_target;
use wamn_connection_type::http_auth::reserved_header;
use wamn_engine::invocation_scope::{INVOCATION_SCOPES_ID, InvocationExecution, InvocationScopes};
use wamn_http_client::{self as http_transport, Protocols, Schemes};
use wamn_package::{ComponentConnectionAlias, ComponentConnectionType};
use wash_runtime::engine::ctx::{ActiveCtx, SharedCtx, extract_active_ctx};
use wash_runtime::engine::workload::WorkloadItem;
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::wasmtime::component::Accessor;
use wash_runtime::wit::{WitInterface, WitWorld};

use crate::byte_stream::Device;
use crate::config::{ConnectionConfig, HttpConnectionConfig};
use crate::native_operation::native_workload::native_component_name;
use crate::pending::{Pending, Saved};
use crate::serving_context::ServingContext;
use tokio::sync::watch;

mod bindings {
    wash_runtime::wasmtime::component::bindgen!({
        path: "../../wit/wamn-connection",
        inline: "package wamn:edge; world edge-http { import wamn:connection/http@0.1.0; }",
        imports: { default: async | trappable },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}

use bindings::wamn::connection::http::{self, ConnectionError as Error, Header, Request, Response};

// Match the cloud limits in crates/http/src/transport.rs.
pub(crate) const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_HEADERS: usize = 100;

#[derive(Debug)]
pub(crate) struct Connection {
    config: HttpConnectionConfig,
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

#[derive(Debug)]
struct Binding {
    connection: Arc<Connection>,
    read_only: bool,
}

#[derive(Debug)]
pub(crate) struct ComponentConnections {
    pending: Arc<Pending>,
    bindings: HashMap<String, Binding>,
    pub(crate) devices: HashMap<String, Arc<Device>>,
}

#[derive(Debug)]
pub(crate) struct Connections {
    senders: HashMap<String, Arc<Connection>>,
    pending: Arc<Pending>,
    scopes: Arc<InvocationScopes>,
    components: HashMap<String, Arc<ComponentConnections>>,
}

impl Connections {
    pub(crate) fn new(
        release: &ServingContext,
        settings: HashMap<String, ConnectionConfig>,
        loop_connection: Option<&str>,
        scopes: Arc<InvocationScopes>,
        pending: Arc<Pending>,
    ) -> anyhow::Result<Self> {
        enum Target {
            Http(Arc<Connection>),
            Device(Arc<Device>),
        }
        let mut connections = HashMap::new();
        for (name, config) in settings {
            let target = match config {
                ConnectionConfig::Http(config) => Target::Http(Arc::new(
                    Connection::new(config).with_context(|| format!("connection {name}"))?,
                )),
                ConnectionConfig::Tcp(config) => Target::Device(Arc::new(Device::Tcp(config))),
                ConnectionConfig::Serial(config) => {
                    Target::Device(Arc::new(Device::serial(config)))
                }
            };
            connections.insert(name, target);
        }
        let mut components = HashMap::new();
        // admitted_components preserves manifest order.
        for (fact, declared) in release
            .components()
            .iter()
            .zip(&release.manifest().components)
        {
            let mut bindings = HashMap::new();
            let mut devices = HashMap::new();
            for requirement in &declared.descriptor.connections {
                let name = match &requirement.store_alias {
                    ComponentConnectionAlias::Name(name) => name,
                    ComponentConnectionAlias::Configuration { parameter } => {
                        anyhow::bail!("configured connection {parameter} is unsupported")
                    }
                };
                anyhow::ensure!(
                    loop_connection != Some(name.as_str()),
                    "connection {name} is reserved for the device loop"
                );
                let read_only = requirement
                    .mode
                    .read_only(&declared.package_id, name)
                    .with_context(|| format!("invalid mode for connection {name}"))?;
                if requirement.requirement_type == ComponentConnectionType::Device {
                    anyhow::ensure!(!read_only, "device connection {name} requires mode write");
                }
                let connection = connections
                    .get(name.as_str())
                    .with_context(|| format!("missing settings for connection {name}"))?;
                match (requirement.requirement_type, connection) {
                    (ComponentConnectionType::Http, Target::Http(connection)) => {
                        bindings.insert(
                            name.to_string(),
                            Binding {
                                connection: Arc::clone(connection),
                                read_only,
                            },
                        );
                    }
                    (ComponentConnectionType::Device, Target::Device(device)) => {
                        devices.insert(name.to_string(), Arc::clone(device));
                    }
                    _ => anyhow::bail!("connection {name} type does not match its interface"),
                }
            }
            components.insert(
                native_component_name(fact)?,
                Arc::new(ComponentConnections {
                    bindings,
                    devices,
                    pending: Arc::clone(&pending),
                }),
            );
        }
        let senders = connections
            .into_iter()
            .filter_map(|(name, target)| match target {
                Target::Http(connection) if connection.config.store_and_forward.is_some() => {
                    Some((name, connection))
                }
                _ => None,
            })
            .collect();
        Ok(Self {
            senders,
            pending,
            scopes,
            components,
        })
    }
    pub(crate) fn start(
        &self,
        stopped: &watch::Receiver<bool>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        self.senders
            .iter()
            .map(|(name, connection)| {
                let pending = Arc::clone(&self.pending);
                let connection = Arc::clone(connection);
                let name = name.to_owned();
                let mut stopped = stopped.clone();
                tokio::spawn(async move {
                    let retry = connection
                        .config
                        .store_and_forward
                        .as_ref()
                        .expect("sender has retry settings");
                    tokio::select! {
                        biased;
                        _ = stopped.wait_for(|stop| *stop) => (),
                        () = pending.run(&name, &connection, retry) => (),
                    }
                })
            })
            .collect()
    }
}

#[async_trait::async_trait]
impl HostPlugin for Connections {
    fn id(&self) -> &'static str {
        "wamn-edge-connections"
    }
    fn world(&self) -> WitWorld {
        WitWorld {
            imports: ComponentConnectionType::Http
                .interfaces()
                .chain(ComponentConnectionType::Device.interfaces())
                .map(WitInterface::from)
                .collect(),
            exports: HashSet::new(),
        }
    }
    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        _: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        let WorkloadItem::Component(component) = &*item else {
            anyhow::bail!("connection requires an application component");
        };
        let bound = self
            .components
            .get(component.name())
            .context("unknown component")?;
        item.add_plugin(bound.id(), Arc::clone(bound) as _);
        item.add_plugin(INVOCATION_SCOPES_ID, Arc::clone(&self.scopes) as _);
        let linker = item.linker()?;
        http::add_to_linker::<_, SharedCtx>(linker, extract_active_ctx)?;
        crate::byte_stream::add_to_linker::<_, SharedCtx>(linker, extract_active_ctx)?;
        Ok(())
    }
}

const COMPONENT_CONNECTIONS: &str = "wamn-edge-component-connections";

impl HostPlugin for ComponentConnections {
    fn id(&self) -> &'static str {
        COMPONENT_CONNECTIONS
    }
    fn world(&self) -> WitWorld {
        WitWorld {
            imports: HashSet::new(),
            exports: HashSet::new(),
        }
    }
}

pub(crate) fn invocation<T: Send + 'static>(
    accessor: &Accessor<T, SharedCtx>,
) -> wash_runtime::wasmtime::Result<(
    Arc<ComponentConnections>,
    Option<InvocationExecution>,
    crate::writes::Writes,
)> {
    accessor.with(|mut access| {
        let ctx = access.get();
        let scopes = ctx.try_get_plugin::<InvocationScopes>(INVOCATION_SCOPES_ID)?;
        Ok::<_, wash_runtime::wasmtime::Error>((
            ctx.try_get_plugin::<ComponentConnections>(COMPONENT_CONNECTIONS)?,
            scopes.execution(&ctx.component_id),
            scopes
                .read(&ctx.component_id, crate::writes::Writes::clone)
                .ok_or_else(|| wash_runtime::wasmtime::Error::msg("missing write state"))?,
        ))
    })
}

pub(crate) fn direct_deadline(execution: &InvocationExecution) -> Instant {
    (execution.deadline() - Duration::from_secs(1)).min(Instant::now() + Duration::from_secs(30))
}

impl http::Host for ActiveCtx<'_> {}
impl<T: Send + 'static> http::HostWithStore<T> for SharedCtx {
    async fn send(
        accessor: &Accessor<T, Self>,
        request: Request,
    ) -> wash_runtime::wasmtime::Result<Result<Response, Error>> {
        let (component, execution, writes) = invocation(accessor)?;
        let Some(execution) = execution else {
            return Ok(Err(Error::AttestationInvalid));
        };
        let deadline = direct_deadline(&execution);
        Ok(execution
            .run(component.send(request, deadline, writes))
            .await
            .unwrap_or(Err(Error::Timeout)))
    }
}

impl ComponentConnections {
    async fn send(
        &self,
        request: Request,
        deadline: Instant,
        writes: crate::writes::Writes,
    ) -> Result<Response, Error> {
        let (name, binding) = self
            .bindings
            .get_key_value(&request.requirement)
            .ok_or(Error::Unbound)?;
        let method = request.method.to_ascii_uppercase();
        let read = matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS");
        if !read && binding.read_only {
            return Err(Error::AuthorityDenied);
        }
        let connection = &binding.connection;
        let save = !read && connection.config.store_and_forward.is_some();
        if deadline <= Instant::now() {
            if save {
                tracing::error!(connection=%name, "could not save request: deadline elapsed");
            } else {
                tracing::warn!(connection=%name, "direct call failed: deadline elapsed");
            }
            return Err(Error::Timeout);
        }
        if save && !matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE") {
            return Err(Error::Incompatible);
        }
        let mut outbound = connection.prepare(
            &request.method,
            &request.path_and_query,
            request.body.unwrap_or_default(),
        )?;
        apply_headers(
            outbound.headers_mut(),
            request.headers,
            request.idempotency_key,
        )?;
        if save {
            check_headers(outbound.headers(), (1, "authorization: Bearer x\r\n".len()))
                .ok_or(Error::Incompatible)?;
            let (parts, body) = outbound.into_parts();
            let headers = parts
                .headers
                .iter()
                .filter(|(name, _)| **name != HOST && **name != CONTENT_LENGTH)
                .map(|(name, value)| {
                    Ok((
                        name.as_str(),
                        value.to_str().map_err(|_| Error::Incompatible)?,
                    ))
                })
                .collect::<Result<Vec<_>, Error>>()?;
            let body = String::from_utf8(body).map_err(|_| Error::Incompatible)?;
            if !crate::pending::valid_write(&body) {
                return Err(Error::Incompatible);
            }
            let headers = serde_json::to_string(&headers).expect("text headers serialize");
            let save = self.pending.save(
                writes,
                request.requirement,
                request.method,
                request.path_and_query,
                headers,
                body,
            );
            timeout_at(deadline, save)
                .await
                .map_err(|_| {
                    tracing::error!(connection=%name, "save not confirmed before the deadline");
                    Error::Timeout
                })?
                .map_err(|_| Error::Transport("could not save request".into()))?
                .then_some(())
                .ok_or_else(|| Error::Transport("request store full".into()))?;
            return Ok(Response {
                external_system: None,
                status: 202,
                headers: vec![],
                body: vec![],
            });
        }
        let direct = async {
            let response = connection
                .dispatch(
                    outbound,
                    (!read && writes.is_claimed()).then_some((&writes, deadline)),
                )
                .await?;
            receive(response).await
        };
        timeout_at(deadline, direct)
            .await
            .unwrap_or_else(|error| Err((Error::Timeout, error.to_string())))
            .map_err(|(error, reason)| {
                tracing::warn!(connection=%name, %reason, "direct call failed");
                error
            })
    }
}

pub(crate) fn bounded(mut message: String) -> String {
    message.truncate(message.floor_char_boundary(1024));
    message
}

fn cause(context: &str, error: impl Into<anyhow::Error>) -> String {
    use std::fmt::Write as _;

    let mut message = context.to_owned();
    for source in error.into().chain() {
        // Hyper 1.12 can include a trailer value in an InvalidInput message.
        if let Some(error) = source.downcast_ref::<std::io::Error>()
            && error.kind() == std::io::ErrorKind::InvalidInput
        {
            write!(message, ": {}", error.kind()).unwrap();
        } else {
            write!(message, ": {source}").unwrap();
        }
    }
    bounded(message)
}

pub(crate) enum Delivery {
    Answer(u16, Vec<u8>),
    Down(String),
    Refused(String),
}

impl Connection {
    pub(crate) fn new(config: HttpConnectionConfig) -> anyhow::Result<Self> {
        let tls = connector(&config)?;
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(10))
            .pool_timer(TokioTimer::new())
            .retry_canceled_requests(false)
            .http1_max_headers(MAX_HEADERS)
            .http1_max_buf_size(MAX_HEADER_BYTES)
            .build(tls);
        Ok(Self { config, client })
    }
    async fn dispatch(
        self: &Arc<Self>,
        mut outbound: hyper::Request<Vec<u8>>,
        claim: Option<(&crate::writes::Writes, Instant)>,
    ) -> Result<hyper::Response<hyper::body::Incoming>, (Error, String)> {
        if let Some(path) = &self.config.token_file {
            let path = Arc::clone(path);
            let token = tokio::task::spawn_blocking(move || authorization(&path))
                .await
                .map_err(|_| {
                    (
                        Error::CredentialUnavailable,
                        "token reader unavailable".into(),
                    )
                })?
                .map_err(|error| {
                    (
                        Error::CredentialUnavailable,
                        cause("token unavailable", error),
                    )
                })?;
            outbound.headers_mut().insert(AUTHORIZATION, token);
        }
        check_headers(outbound.headers(), (0, 0))
            .ok_or_else(|| (Error::Incompatible, "header limit exceeded".into()))?;
        let mut request = outbound.map(|body| Full::new(Bytes::from(body)));
        let result = if let Some((writes, deadline)) = claim {
            // Hyper publishes the connection after DNS, TCP and TLS, before sending
            // the request. Limit that phase separately, even on a short call.
            let mut connected =
                hyper_util::client::legacy::connect::capture_connection(&mut request);
            let now = Instant::now();
            let connect_by =
                now + (deadline.saturating_duration_since(now) / 2).min(Duration::from_secs(5));
            writes
                .begin()
                .map_err(|_| (Error::Timeout, "claim has ended".into()))?;
            let send = self.client.request(request);
            tokio::pin!(send);
            tokio::select! {
                biased;
                result = &mut send => {
                    if result.is_err() && connected.connection_metadata().is_none() {
                        writes.unsent();
                    }
                    result
                }
                timed_out = async {
                    timeout_at(connect_by, connected.wait_for_connection_metadata())
                        .await
                        .is_err()
                } => {
                    if timed_out {
                        writes.unsent();
                        return Err((Error::Timeout, "HTTP connect timeout".into()));
                    }
                    send.await
                }
            }
        } else {
            self.client.request(request).await
        };
        result.map_err(|error| {
            let detail = if error.is_connect() {
                "connection-client-unavailable"
            } else {
                "HTTP request failed"
            };
            (Error::Transport(detail.into()), cause(detail, error))
        })
    }

    fn restore(&self, row: &Saved) -> anyhow::Result<hyper::Request<Vec<u8>>> {
        anyhow::ensure!(
            crate::pending::valid_write(&row.body)
                && matches!(
                    row.method.to_ascii_uppercase().as_str(),
                    "POST" | "PUT" | "PATCH" | "DELETE"
                ),
            "invalid saved write"
        );
        let mut request = self
            .prepare(&row.method, &row.path, row.body.as_bytes().to_vec())
            .map_err(|_| anyhow::anyhow!("invalid saved target"))?;
        let headers: Vec<(String, String)> = serde_json::from_str(&row.headers)?;
        anyhow::ensure!(headers.len() <= MAX_HEADERS, "too many saved headers");
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes())?;
            anyhow::ensure!(
                name != AUTHORIZATION && (!reserved_header(&name) || name == "idempotency-key"),
                "invalid saved header"
            );
            request
                .headers_mut()
                .append(name, HeaderValue::from_str(&value)?);
        }
        Ok(request)
    }

    pub(crate) async fn deliver(self: &Arc<Self>, row: &Saved) -> Delivery {
        let Ok(request) = self.restore(row) else {
            return Delivery::Refused("invalid saved request".into());
        };
        let response = match self.dispatch(request, None).await {
            Ok(response) => response,
            Err((Error::Incompatible, reason)) => return Delivery::Refused(reason),
            Err((_, reason)) => return Delivery::Down(reason),
        };
        let status = response.status().as_u16();
        if status == 401 {
            return Delivery::Down("HTTP 401".into());
        }
        match read_response(response).await {
            Ok((_, body)) => Delivery::Answer(status, body),
            Err(ResponseError::Limit) => Delivery::Answer(status, Vec::new()),
            Err(ResponseError::Lost(error)) => Delivery::Down(cause("response lost", error)),
        }
    }

    fn prepare(
        &self,
        method: &str,
        path: &str,
        body: Vec<u8>,
    ) -> Result<hyper::Request<Vec<u8>>, Error> {
        if body.len() > MAX_BODY_BYTES {
            return Err(Error::Incompatible);
        }
        let target = normalize_portable_http_target(path).map_err(|_| Error::AuthorityDenied)?;
        let base = &self.config.url;
        let endpoint = format!("{}{}", base.canonical_base_url(), target.as_str());
        let (_, url) = bound_http_target(base, &endpoint).map_err(|_| Error::AuthorityDenied)?;
        let uri: hyper::Uri = url.parse().map_err(|_| Error::Incompatible)?;
        let host = HeaderValue::from_str(uri.authority().ok_or(Error::Incompatible)?.as_str())
            .map_err(|_| Error::Incompatible)?;
        hyper::Request::builder()
            .method(method)
            .uri(uri)
            .header(HOST, host)
            .header(CONTENT_LENGTH, body.len())
            .body(body)
            .map_err(|_| Error::Incompatible)
    }
}
fn apply_headers(
    headers: &mut HeaderMap,
    guest: Vec<Header>,
    key: Option<String>,
) -> Result<(), Error> {
    if guest.len() > MAX_HEADERS
        || guest
            .iter()
            .map(|h| h.name.len() + h.value.len())
            .sum::<usize>()
            > MAX_HEADER_BYTES
        || key.as_ref().is_some_and(|k| k.len() > MAX_HEADER_BYTES)
    {
        return Err(Error::Incompatible);
    }
    for header in guest {
        let name =
            HeaderName::from_bytes(header.name.as_bytes()).map_err(|_| Error::AuthorityDenied)?;
        if matches!(name.as_str(), "x-http-method-override" | "x-http-method") {
            continue;
        }
        if name == AUTHORIZATION || reserved_header(&name) {
            return Err(Error::AuthorityDenied);
        }
        let value = HeaderValue::from_bytes(&header.value).map_err(|_| Error::AuthorityDenied)?;
        headers.append(name, value);
    }
    if let Some(key) = key {
        headers.insert(
            "idempotency-key",
            HeaderValue::from_str(&key).map_err(|_| Error::Incompatible)?,
        );
    }
    Ok(())
}

fn check_headers(
    headers: &HeaderMap,
    (mut count, mut bytes): (usize, usize),
) -> Option<(usize, usize)> {
    for (name, value) in headers {
        count += 1;
        bytes += name.as_str().len() + value.as_bytes().len() + 4;
        if count > MAX_HEADERS || bytes > MAX_HEADER_BYTES {
            return None;
        }
    }
    Some((count, bytes))
}

enum ResponseError {
    Limit,
    Lost(hyper::Error),
}

async fn read_response(
    response: hyper::Response<hyper::body::Incoming>,
) -> Result<(hyper::http::response::Parts, Vec<u8>), ResponseError> {
    let (parts, mut body) = response.into_parts();
    let mut budget = check_headers(&parts.headers, (0, 0)).ok_or(ResponseError::Limit)?;
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(ResponseError::Lost)?;
        if let Some(data) = frame.data_ref() {
            if data.len() > MAX_BODY_BYTES - bytes.len() {
                return Err(ResponseError::Limit);
            }
            bytes.extend_from_slice(data);
        }
        if let Some(trailers) = frame.trailers_ref() {
            budget = check_headers(trailers, budget).ok_or(ResponseError::Limit)?;
        }
    }
    Ok((parts, bytes))
}

async fn receive(
    response: hyper::Response<hyper::body::Incoming>,
) -> Result<Response, (Error, String)> {
    let (parts, bytes) = read_response(response).await.map_err(|error| {
        let reason = match error {
            ResponseError::Limit => "response limit exceeded".into(),
            ResponseError::Lost(error) => cause("response lost", error),
        };
        (Error::Transport("connection-response-lost".into()), reason)
    })?;
    Ok(Response {
        external_system: None,
        status: parts.status.as_u16(),
        headers: parts
            .headers
            .iter()
            .map(|(name, value)| Header {
                name: name.to_string(),
                value: value.as_bytes().to_vec(),
            })
            .collect(),
        body: bytes,
    })
}

/// Check permissions on the open file before reading either credential.
#[expect(
    clippy::verbose_bit_mask,
    reason = "a mode reads as octal permission bits"
)]
pub(crate) fn read_private_file(path: &Path, limit: u64) -> anyhow::Result<String> {
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mode = file
        .metadata()
        .with_context(|| format!("inspect {}", path.display()))?
        .permissions()
        .mode();
    anyhow::ensure!(
        mode & 0o077 == 0,
        "{} has mode {:o}; only its owner may have access (mode 0400 or 0600)",
        path.display(),
        mode & 0o777
    );
    std::io::read_to_string(file.take(limit)).with_context(|| format!("read {}", path.display()))
}

pub(super) fn authorization(path: &Path) -> anyhow::Result<HeaderValue> {
    let token = read_private_file(path, (MAX_HEADER_BYTES + 1) as u64).context("token_file")?;
    anyhow::ensure!(
        token.len() <= MAX_HEADER_BYTES,
        "token_file {} too large",
        path.display()
    );
    let token = token.trim();
    anyhow::ensure!(
        !token.is_empty(),
        "the token file {} is empty",
        path.display()
    );
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
        .with_context(|| format!("invalid token_file {}", path.display()))?;
    value.set_sensitive(true);
    Ok(value)
}

/// Allow plain HTTP only for an HTTP URL. HTTPS requires system roots or `ca_file`.
fn connector(config: &HttpConnectionConfig) -> anyhow::Result<HttpsConnector<HttpConnector>> {
    let roots = roots(config.ca_file.as_deref())?;
    let schemes = match config.url.authority().scheme() {
        HttpScheme::Http => Schemes::HttpAndHttps,
        HttpScheme::Https => {
            anyhow::ensure!(!roots.is_empty(), "the HTTPS client trusts no certificate");
            Schemes::HttpsOnly
        }
    };
    let tls = client_tls(roots)?;
    Ok(http_transport::tls_connector(
        tls,
        HttpConnector::new(),
        schemes,
        Protocols::Http1,
    ))
}

pub(crate) fn roots(ca_file: Option<&Path>) -> anyhow::Result<rustls::RootCertStore> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if let Some(ca_file) = ca_file {
        for certificate in CertificateDer::pem_file_iter(ca_file)
            .with_context(|| format!("read the ca file {}", ca_file.display()))?
        {
            roots
                .add(certificate.context("parse the ca file")?)
                .context("trust the ca file")?;
        }
    }
    Ok(roots)
}

pub(crate) fn client_tls(roots: rustls::RootCertStore) -> anyhow::Result<rustls::ClientConfig> {
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .context("select the TLS versions")?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(tls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::EdgeStore;

    #[tokio::test]
    async fn a_stalled_tls_handshake_leaves_the_request_unsent() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config =
            toml::from_str(&format!("url='https://{}'", listener.local_addr().unwrap())).unwrap();
        let connection = Arc::new(Connection::new(config).unwrap());
        let outbound = connection.prepare("POST", "/write", Vec::new()).unwrap();
        let writes = crate::writes::Writes::claimed();
        let deadline = Instant::now() + Duration::from_secs(30);
        let call = connection.dispatch(outbound, Some((&writes, deadline)));
        tokio::pin!(call);
        let (_peer, _) = tokio::select! {
            accepted = listener.accept() => accepted.unwrap(),
            _ = &mut call => panic!("write ended before connecting"),
        };
        tokio::time::pause();
        assert!(matches!(call.await, Err((Error::Timeout, _))));
        assert!(Instant::now() < deadline);
        assert!(!writes.close());
    }

    #[tokio::test]
    async fn undeclared_connection_is_unbound_even_with_settings() {
        let directory = tempfile::tempdir().unwrap();
        let settings =
            toml::from_str::<crate::EdgeConfig>(include_str!("../edge.example.toml")).unwrap();
        let store = EdgeStore::open(directory.path().join("edge.db"))
            .await
            .unwrap();
        let pending = Pending::new(store, &settings.store, &settings.connection)
            .await
            .unwrap();
        let component = ComponentConnections {
            devices: HashMap::new(),
            bindings: HashMap::new(),
            pending,
        };
        let result = component
            .send(
                Request {
                    requirement: "readings".into(),
                    method: "GET".into(),
                    path_and_query: "/counter/get".into(),
                    headers: vec![],
                    body: None,
                    idempotency_key: None,
                },
                Instant::now() + Duration::from_secs(30),
                crate::writes::Writes::default(),
            )
            .await;
        assert!(matches!(result, Err(Error::Unbound)));
    }

    #[tokio::test]
    async fn read_only_connection_neither_sends_nor_saves_a_post() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let token = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(token.path(), "device-test").unwrap();
        let directory = tempfile::tempdir().unwrap();
        let mut settings = toml::from_str::<crate::EdgeConfig>(
            &include_str!("../edge.example.toml")
                .replace(
                    "routes.example.test",
                    &listener.local_addr().unwrap().to_string(),
                )
                .replace("/etc/wamn-edge/device.pat", token.path().to_str().unwrap()),
        )
        .unwrap();
        let store = EdgeStore::open(directory.path().join("edge.db"))
            .await
            .unwrap();
        let pending = Pending::new(store.clone(), &settings.store, &settings.connection)
            .await
            .unwrap();
        let ConnectionConfig::Http(config) = settings.connection.remove("readings").unwrap() else {
            panic!("expected HTTP")
        };
        let connection = Connection::new(config).unwrap();
        let component = ComponentConnections {
            devices: HashMap::new(),
            bindings: HashMap::from([(
                "readings".into(),
                Binding {
                    connection: Arc::new(connection),
                    read_only: true,
                },
            )]),
            pending,
        };
        let result = component
            .send(
                Request {
                    requirement: "readings".into(),
                    method: "POST".into(),
                    path_and_query: "/counter/create".into(),
                    headers: vec![],
                    body: Some(br#"[{"request_id":"r"}]"#.to_vec()),
                    idempotency_key: None,
                },
                Instant::now() + Duration::from_secs(1),
                crate::writes::Writes::default(),
            )
            .await;
        assert!(matches!(result, Err(Error::AuthorityDenied)));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM pending_request")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
}
