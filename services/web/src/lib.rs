//! Route public hosts and application mounts to chart-owned Services.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, combinators::UnsyncBoxBody};
use hyper::header::{
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HOST, LOCATION,
};
use hyper::service::service_fn;
use hyper::{Method, Response, StatusCode};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioIo, TokioTimer};
use object_store::{ObjectStore, ObjectStoreExt as _};
use rustls::pki_types::pem::PemObject as _;
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tracing::Instrument as _;
use wamn_http_client::{self as http_transport, Protocols, Schemes};
use wamn_kubernetes::web_release::{
    LiveRelease, PublicHost, Releases, RouteLookup, ServiceAddress,
};
use wamn_kubernetes_client::client::KubernetesApi;
use wamn_registry::{
    name::{management_host, org_audience, org_host, valid_resource_segment},
    platform_domain::PlatformDomain,
};
use wamn_routes::{HostRouteSet, host_route_path_prefix};

use upstream::{Destination, Proxy};

const LISTEN_PORT: u16 = 8080;
// The probes have their own listener, so that they never wait in the listen
// queue behind request connections.
const HEALTH_PORT: u16 = 8081;
const LISTEN_BACKLOG: u32 = 4096;
/// The default of [`WebConfig::max_connections`]. An idle connection measured
/// 18 KiB, and a proxied request adds its upstream connection, so 1024
/// connections take about 40 MiB of the 128 MiB edge memory limit. The rest
/// holds the route table and the refused connections of a burst.
const MAX_CONNECTIONS: NonZeroUsize = NonZeroUsize::new(1024).expect("the limit is not zero");
// The kubelet readiness probe and the load balancer health check read this path.
const HEALTH_PATH: &str = "/healthz";
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);
// Leave time for the process to exit within the pod termination grace period.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);
const IDENTITY_CA: &str = "/etc/wamn-edge/identity-ca/ca.crt";
// Leave time for routing and for the host's 30-second execution deadline.
const PROXY_TIMEOUT: Duration = Duration::from_secs(60);

const IMMUTABLE: &str = "public, max-age=31536000, immutable";
// The UI creates style elements and sets inline styles. Scripts load from the same origin.
const PLATFORM_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; connect-src 'self'";

mod browser;
mod browser_session;
mod proxy_trace;
mod upstream;

/// The platform chart supplies web settings in a mounted JSON file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebConfig {
    /// Base domain used for org and environment public hosts.
    pub platform_domain: PlatformDomain,
    /// Empty if there is no bucket, otherwise `gs://<bucket>` or `s3://<bucket>`.
    pub bucket: String,
    /// HTTPS origin of identity's password listener.
    pub identity_password_url: String,
    /// Trusted proxy addresses counted from the direct peer toward the client.
    pub trusted_proxy_hops: usize,
    /// Maximum age of a reusable upstream connection, in seconds.
    #[serde(
        default = "default_upstream_renewal",
        deserialize_with = "deserialize_upstream_renewal"
    )]
    pub upstream_connection_renewal_seconds: u64,
    /// The most connections that the edge serves at once. It answers a request
    /// on a connection over the limit with 503 at once and closes it.
    #[serde(default = "default_max_connections")]
    pub max_connections: NonZeroUsize,
    /// Maximum concurrent update streams in this process.
    #[serde(default = "default_max_streams")]
    pub max_streams: NonZeroUsize,
}

const fn default_max_streams() -> NonZeroUsize {
    NonZeroUsize::new(512).unwrap()
}

const fn default_max_connections() -> NonZeroUsize {
    MAX_CONNECTIONS
}

const fn default_upstream_renewal() -> u64 {
    3
}

fn deserialize_upstream_renewal<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u64, D::Error> {
    const RENEWAL_EXPECTED: &str =
        "upstream_connection_renewal_seconds must be an integer from 1 to 4 seconds";
    let value = serde_json::Number::deserialize(deserializer)
        .map_err(|error| serde::de::Error::custom(format_args!("{RENEWAL_EXPECTED}. {error}")))?;
    value
        .as_u64()
        .filter(|seconds| (1..=4).contains(seconds))
        .ok_or_else(|| serde::de::Error::custom(format_args!("{RENEWAL_EXPECTED}. Got {value}")))
}

const APP_BASE_MARKER: &str = "<!--wamn-app-base-->";

fn web_root(row: &LiveRelease) -> Option<String> {
    if let Some(platform_ui) = &row.release.platform_ui {
        return Some(format!("platform-ui/sha256-{}", platform_ui.hex()));
    }
    let client = row.client.as_ref()?;
    Some(format!("clients/{}/{}", client.package, client.web.hex()))
}

#[derive(Debug)]
struct File {
    bytes: Bytes,
    content_type: String,
}

#[derive(Debug)]
struct Web {
    store: Option<Arc<dyn ObjectStore>>,
}

const OAUTH_CALLBACK: &str = "/oauth/callback";

#[derive(Clone, Copy)]
struct OAuthCallback;

impl Web {
    async fn answer(
        &self,
        row: &LiveRelease,
        path: &str,
        method: &Method,
        platform_domain: &PlatformDomain,
    ) -> anyhow::Result<Response<Full<Bytes>>> {
        if method != Method::GET && method != Method::HEAD {
            return Ok(empty(StatusCode::METHOD_NOT_ALLOWED));
        }
        let callback = path == OAUTH_CALLBACK && row.release.platform_ui.is_some();
        let path = path.trim_start_matches('/');
        let pinned_path = path.starts_with("clients/") || path.starts_with("platform-ui/");
        let static_file = path == "config.json"
            || path.starts_with("assets/")
            || (path == "sw.js" && row.mount.is_some());
        // Screen routes can encode parameters. Object keys remain literal.
        if path.split('/').any(|part| part == "." || part == "..")
            || path.contains('\\')
            || (path.contains('%') && (pinned_path || static_file))
        {
            return Ok(empty(StatusCode::BAD_REQUEST));
        }
        let root = web_root(row);
        let pinned = root.as_ref().and_then(|root| {
            path.strip_prefix(root)
                .and_then(|tail| tail.strip_prefix('/'))
        });
        let (file, pinned) = if let Some(file) = pinned {
            (file, true)
        } else if pinned_path {
            return Ok(empty(StatusCode::NOT_FOUND));
        } else if static_file {
            (path, false)
        } else {
            ("index.html", false)
        };
        let config = file == "config.json";
        let platform_page =
            row.release.platform_ui.is_some() && matches!(file.rsplit_once('.'), Some((_, "html")));
        let file = if config {
            let target = if let Some(project) = &row.release.project {
                let Some(client) = &row.client else {
                    return Ok(empty(StatusCode::NOT_FOUND));
                };
                serde_json::json!({
                    "org": row.org,
                    "org_host": org_host(&row.org, platform_domain),
                    "project": project,
                    "release": row.release.digest,
                    "web": client.web,
                })
            } else {
                serde_json::json!({"org":row.org})
            };
            File {
                bytes: serde_json::to_vec(&target)?.into(),
                content_type: "application/json".into(),
            }
        } else {
            let Some(root) = root else {
                return Ok(empty(StatusCode::NOT_FOUND));
            };
            let Some(store) = &self.store else {
                return Ok(empty(StatusCode::SERVICE_UNAVAILABLE));
            };
            let key = format!("{root}/{file}");
            let result = match store.get(&object_store::path::Path::from(key)).await {
                Ok(result) => result,
                Err(object_store::Error::NotFound { .. }) => {
                    return Ok(empty(StatusCode::NOT_FOUND));
                }
                Err(error) => return Err(error.into()),
            };
            let content_type = result
                .attributes
                .get(&object_store::Attribute::ContentType)
                .map_or_else(
                    || content_type(file).to_owned(),
                    |value| value.as_ref().to_owned(),
                );
            let bytes = result.bytes().await?;
            let bytes = if file == "index.html"
                && let Some(mount) = row.mount.as_deref()
                && let Ok(html) = std::str::from_utf8(&bytes)
                && html.contains(APP_BASE_MARKER)
            {
                // Both segments of the mount are URL-safe registry slugs.
                html.replacen(APP_BASE_MARKER, &format!(r#"<base href="{mount}">"#), 1)
                    .into()
            } else {
                bytes
            };
            File {
                bytes,
                content_type,
            }
        };
        let length = file.bytes.len();
        let mut response = Response::builder();
        if callback {
            response = response.extension(OAuthCallback);
        }
        if platform_page {
            response = response.header(CONTENT_SECURITY_POLICY, PLATFORM_CSP);
        }
        Ok(response
            .header(CONTENT_TYPE, file.content_type)
            .header(CONTENT_LENGTH, length)
            .header(
                CACHE_CONTROL,
                if pinned && !config {
                    IMMUTABLE
                } else {
                    "no-cache"
                },
            )
            .body(Full::new(if method == Method::HEAD {
                Bytes::new()
            } else {
                file.bytes
            }))?)
    }
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn empty(status: StatusCode) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(CACHE_CONTROL, "no-cache")
        .body(Full::new(Bytes::new()))
        .expect("a constant response is valid")
}

type TlsConnector = hyper_rustls::HttpsConnector<HttpConnector>;

type ProxyBody = UnsyncBoxBody<Bytes, hyper::Error>;

fn boxed(response: Response<Full<Bytes>>) -> Response<ProxyBody> {
    response.map(|body| body.map_err(|never| match never {}).boxed_unsync())
}

fn remove_hop_headers(headers: &mut hyper::HeaderMap) {
    let named: Vec<_> = headers
        .get_all(hyper::header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| hyper::header::HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

/// Match an endpoint and its descendants on a path segment boundary.
fn at_path(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
}

#[derive(Debug, PartialEq, Eq)]
enum PlatformAction {
    Proxy,
    Page,
    Missing,
    Redirect(String),
}

fn platform_action(
    host: PublicHost,
    org: &wamn_registry::OrgId,
    domain: &PlatformDomain,
    uri: &hyper::Uri,
) -> PlatformAction {
    let path = uri.path();
    if path.starts_with("/password/") {
        return PlatformAction::Proxy;
    }
    if let Some((_, attachment)) = HostRouteSet::Control.by_path(path) {
        return if host == PublicHost::Management
            || attachment.route.authority.served_on_application_host()
        {
            PlatformAction::Proxy
        } else {
            PlatformAction::Missing
        };
    }
    if path.starts_with(host_route_path_prefix()) || path.starts_with("/api/") {
        return PlatformAction::Missing;
    }
    if path == OAUTH_CALLBACK {
        return match host {
            PublicHost::Management => PlatformAction::Page,
            PublicHost::Application => PlatformAction::Missing,
        };
    }
    let mut target = match host {
        PublicHost::Management if path == "/" => format!("/{}", org_audience(org)),
        PublicHost::Application
            if path.starts_with("/urn:") && at_path(&path[1..], &org_audience(org)) =>
        {
            format!("https://{}{path}", management_host(org, domain))
        }
        _ => return PlatformAction::Page,
    };
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    PlatformAction::Redirect(target)
}

fn native_path(tail: &str) -> bool {
    at_path(tail, "files") || at_path(tail, "flow") || at_path(tail, "updates")
}

fn upstream_path(path: &str, app: &wamn_registry::AppName) -> Option<String> {
    if path == "/api/health" || path.starts_with(host_route_path_prefix()) {
        return Some(path.to_owned());
    }
    let tail = path.strip_prefix("/api/")?;
    if native_path(tail) {
        return Some(format!("/api/{app}/{tail}"));
    }
    Some(format!("/{tail}"))
}

fn app_api_path<'a>(path: &'a str, app: &wamn_registry::AppName) -> Option<&'a str> {
    path.strip_prefix("/api/")?
        .strip_prefix(app.as_str())?
        .strip_prefix('/')
}

fn public_location(location: &str, row: &LiveRelease, mounted_control: bool) -> Option<String> {
    let upstream_path = if location.starts_with('/') && !location.starts_with("//") {
        location
    } else {
        let target = location
            .strip_prefix("http://")
            .or_else(|| location.strip_prefix("//"))?;
        let (authority, path) = target.split_at(target.find('/')?);
        let host = authority.strip_suffix(":80").unwrap_or(authority);
        host.eq_ignore_ascii_case(&row.upstream_host)
            .then_some(path)?
    };
    let path = upstream_path.split(['?', '#']).next()?;
    let mount = row.mount.as_ref()?;
    let app = row.release.app.as_ref()?;
    let mount = mount.trim_end_matches('/');
    if let Some(tail) = app_api_path(path, app)
        && native_path(tail)
    {
        let suffix = &upstream_path[path.len()..];
        return Some(format!("{mount}/api/{tail}{suffix}"));
    }
    if path == "/api/health" || (mounted_control && path.starts_with(host_route_path_prefix())) {
        return Some(format!("{mount}{upstream_path}"));
    }
    Some(format!("{mount}/api{upstream_path}"))
}

async fn respond(
    web: &Web,
    releases: &Releases,
    proxy: &Proxy,
    identity_password_url: &str,
    peer: IpAddr,
    trusted_proxy_hops: usize,
    request: hyper::Request<hyper::body::Incoming>,
) -> anyhow::Result<Response<ProxyBody>> {
    let host = request
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (public_host, route) = match releases.route(&host, request.uri().path()).await {
        RouteLookup::Found(host, route) => (host, route),
        RouteLookup::Loading => return Ok(boxed(empty(StatusCode::SERVICE_UNAVAILABLE))),
        RouteLookup::Missing => return Ok(boxed(empty(StatusCode::NOT_FOUND))),
    };
    let public_path = request.uri().path();
    let query = request.uri().query();
    let (path, upstream) = if let Some(mount) = &route.mount {
        let prefix = mount.trim_end_matches('/');
        let tail = public_path.strip_prefix(prefix).context("route mount")?;
        if tail.is_empty() {
            let mut response = empty(StatusCode::PERMANENT_REDIRECT);
            let mut location = mount.to_owned();
            if let Some(query) = query {
                location.push('?');
                location.push_str(query);
            }
            response.headers_mut().insert(LOCATION, location.parse()?);
            return Ok(boxed(response));
        }
        (
            tail,
            upstream_path(
                tail,
                route.release.app.as_ref().context("mounted application")?,
            ),
        )
    } else {
        let upstream = match platform_action(
            public_host,
            &route.org,
            releases.platform_domain(),
            request.uri(),
        ) {
            PlatformAction::Proxy => Some(public_path.to_owned()),
            PlatformAction::Page => None,
            PlatformAction::Missing => return Ok(boxed(empty(StatusCode::NOT_FOUND))),
            PlatformAction::Redirect(location) => {
                return Ok(boxed(
                    Response::builder()
                        .status(StatusCode::TEMPORARY_REDIRECT)
                        .header(CACHE_CONTROL, "no-store")
                        .header(LOCATION, location)
                        .body(Full::default())?,
                ));
            }
        };
        (public_path, upstream)
    };
    if let Some(upstream_path) = upstream {
        return proxy_upstream(
            &route,
            request,
            proxy,
            &host,
            (peer, trusted_proxy_hops),
            upstream_path,
            identity_password_url,
        )
        .await;
    }
    Ok(boxed(
        web.answer(&route, path, request.method(), releases.platform_domain())
            .await?,
    ))
}

fn client_address(
    headers: &hyper::HeaderMap,
    peer: IpAddr,
    trusted_proxy_hops: usize,
) -> anyhow::Result<IpAddr> {
    if trusted_proxy_hops == 0 || !headers.contains_key("x-forwarded-for") {
        return Ok(peer);
    }
    let address = headers
        .get_all("x-forwarded-for")
        .iter()
        .rev()
        .flat_map(|value| value.as_bytes().rsplit(|byte| *byte == b','))
        .nth(trusted_proxy_hops - 1)
        .context("forwarded client address is absent from the trusted proxy chain")?;
    Ok(std::str::from_utf8(address)?.trim().parse()?)
}

#[tracing::instrument(name = "wamn.edge.forward", skip_all)]
async fn proxy_upstream(
    route: &LiveRelease,
    mut request: hyper::Request<hyper::body::Incoming>,
    proxy: &Proxy,
    public_host: &str,
    (peer, trusted_proxy_hops): (IpAddr, usize),
    mut upstream_path: String,
    identity_password_url: &str,
) -> anyhow::Result<Response<ProxyBody>> {
    let public_path = request.uri().path();
    let mounted_control = route
        .mount
        .as_deref()
        .and_then(|mount| public_path.strip_prefix(mount.trim_end_matches('/')))
        .is_some_and(|path| path.starts_with(host_route_path_prefix()));
    let password_request = route.mount.is_none() && public_path.starts_with("/password/");
    let password_route = browser_session::password_route(&request);
    let updates = request.method() == Method::GET
        && route
            .release
            .app
            .as_ref()
            .and_then(|app| app_api_path(&upstream_path, app))
            == Some("updates");
    if let Some(query) = request.uri().query() {
        upstream_path.push('?');
        upstream_path.push_str(query);
    }
    *request.uri_mut() = if password_request {
        format!(
            "{}{upstream_path}",
            identity_password_url.trim_end_matches('/')
        )
    } else {
        format!("http://{}{upstream_path}", route.upstream_host)
    }
    .parse()?;
    let address = client_address(request.headers(), peer, trusted_proxy_hops)?;
    let mut request = match browser_session::forward(request, password_route, password_request)
        .instrument(tracing::info_span!("wamn.edge.session"))
        .await
    {
        Ok(request) => request,
        Err(status) => return Ok(boxed(empty(status))),
    };
    request
        .headers_mut()
        .insert("x-forwarded-for", address.to_string().parse()?);
    let upstream_host = if password_request {
        request
            .uri()
            .authority()
            .context("identity authority")?
            .as_str()
    } else if route.mount.is_some() {
        &route.upstream_host
    } else {
        public_host
    };
    let upstream_host = upstream_host.parse()?;
    request.headers_mut().insert(HOST, upstream_host);
    let upstream = if password_request {
        Destination::Identity
    } else if route.mount.is_some() {
        Destination::Host
    } else {
        Destination::Control
    };
    let permit = if updates {
        let Ok(permit) = Arc::clone(&proxy.streams).try_acquire_owned() else {
            return Ok(boxed(empty(StatusCode::SERVICE_UNAVAILABLE)));
        };
        Some(permit)
    } else {
        None
    };
    let mut response =
        match tokio::time::timeout(PROXY_TIMEOUT, proxy.send(request, upstream)).await {
            Ok(response) => response?,
            Err(_) => return Ok(boxed(empty(StatusCode::GATEWAY_TIMEOUT))),
        };
    if response.status() == StatusCode::OK {
        if permit.is_some() {
            response.extensions_mut().insert(browser::Updates);
        }
        response.body_mut().stream_permit = permit;
    }
    remove_hop_headers(response.headers_mut());
    if password_request {
        return browser_session::respond(password_route, response).await;
    }
    if let Some(location) = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|location| public_location(location, route, mounted_control))
    {
        response.headers_mut().insert(LOCATION, location.parse()?);
    }
    Ok(response.map(http_body_util::BodyExt::boxed_unsync))
}

fn response_headers<T>(response: &mut Response<T>) {
    let callback = response.extensions().get::<OAuthCallback>().is_some();
    let headers = response.headers_mut();
    let policy = if callback {
        headers.insert(
            CACHE_CONTROL,
            hyper::header::HeaderValue::from_static("no-store"),
        );
        "no-referrer"
    } else {
        "same-origin"
    };
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", policy),
        ("strict-transport-security", "max-age=31536000"),
    ] {
        headers.insert(
            hyper::header::HeaderName::from_static(name),
            hyper::header::HeaderValue::from_static(value),
        );
    }
}

#[cfg(test)]
fn proxy(ca: &[u8], renewal: Duration) -> anyhow::Result<Proxy> {
    configured_proxy(ca, renewal, default_max_streams(), |_| {
        ServiceAddress::Unknown
    })
}

fn configured_proxy(
    ca: &[u8],
    renewal: Duration,
    max_streams: NonZeroUsize,
    address: impl Fn(&str) -> ServiceAddress + Send + Sync + 'static,
) -> anyhow::Result<Proxy> {
    ensure!(
        max_streams.get() <= Semaphore::MAX_PERMITS,
        "max_streams exceeds the semaphore limit"
    );
    let connector = HttpConnector::new();
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls::pki_types::CertificateDer::pem_slice_iter(ca) {
        roots.add(cert?)?;
    }
    ensure!(!roots.is_empty(), "identity CA is empty");
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let connector =
        http_transport::tls_connector(tls, connector, Schemes::HttpAndHttps, Protocols::Http1);
    Ok(Proxy::new(connector, renewal, max_streams, address))
}

fn parse_bucket(setting: &str) -> anyhow::Result<Option<(&str, &str)>> {
    if setting.is_empty() {
        return Ok(None);
    }
    let (scheme, bucket) = setting
        .split_once("://")
        .filter(|(scheme, _)| matches!(*scheme, "gs" | "s3"))
        .context("web bucket must use gs:// or s3://")?;
    ensure!(valid_resource_segment(bucket), "invalid web bucket");
    Ok(Some((scheme, bucket)))
}

/// Run the cluster web server until interrupted.
///
/// # Errors
/// Returns an error if the configuration, bucket client, Kubernetes CA or listener fails.
pub async fn serve(path: &Path) -> anyhow::Result<()> {
    let config: WebConfig = serde_json::from_slice(&std::fs::read(path)?)?;
    let store: Option<Arc<dyn ObjectStore>> = match parse_bucket(&config.bucket)? {
        None => None,
        Some(("s3", bucket)) => Some(Arc::new(
            object_store::aws::AmazonS3Builder::from_env()
                .with_bucket_name(bucket)
                .build()
                .context("configure the web bucket from the AWS_* variables")?,
        )),
        Some((_, bucket)) => Some(Arc::new(
            object_store::gcp::GoogleCloudStorageBuilder::from_env()
                .with_bucket_name(bucket)
                .build()?,
        )),
    };
    let web = Web { store };
    let releases = Releases::new(KubernetesApi::in_cluster()?, config.platform_domain);
    ensure!(
        config.identity_password_url.starts_with("https://"),
        "identity password URL must use HTTPS"
    );
    let proxy = configured_proxy(
        &std::fs::read(IDENTITY_CA)?,
        Duration::from_secs(config.upstream_connection_renewal_seconds),
        config.max_streams,
        releases.address_lookup(),
    )?;
    let listener = listen(SocketAddr::from(([0, 0, 0, 0], LISTEN_PORT)))?;
    let health = listen(SocketAddr::from(([0, 0, 0, 0], HEALTH_PORT)))?;
    let front = Arc::new(Front {
        web,
        releases,
        proxy,
        identity_password_url: config.identity_password_url,
        trusted_proxy_hops: config.trusted_proxy_hops,
    });
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let shutdown = async move {
        tokio::select! {
            signal = tokio::signal::ctrl_c() => signal,
            _ = terminate.recv() => Ok(()),
        }
    };
    run(listener, health, front, config.max_connections, shutdown).await
}

/// The shared state of every request.
struct Front {
    web: Web,
    releases: Releases,
    proxy: Proxy,
    identity_password_url: String,
    trusted_proxy_hops: usize,
}

/// Listen with a queue for a burst of new connections. Tokio listens with 128,
/// and a full queue drops new connections, health probes too. The kernel caps
/// the queue at `net.core.somaxconn`, 4096 by default.
fn listen(address: SocketAddr) -> std::io::Result<TcpListener> {
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.set_reuseaddr(true)?;
    socket.bind(address)?;
    socket.listen(LISTEN_BACKLOG)
}

/// Serve the connections of `listener` and the probes of `health` until
/// `shutdown` ends.
async fn run(
    listener: TcpListener,
    health: TcpListener,
    front: Arc<Front>,
    max_connections: NonZeroUsize,
    shutdown: impl Future<Output = std::io::Result<()>>,
) -> anyhow::Result<()> {
    let mut tasks = tokio::task::JoinSet::new();
    // The probes have their own task, so that no accept error or burst of the
    // request listener stops them.
    let (stop, draining) = watch::channel(());
    tasks.spawn(serve_probes(health, Arc::clone(&front), draining));
    let permits = Arc::new(Semaphore::new(max_connections.get()));
    let routes = front.releases.watch();
    tokio::pin!(routes, shutdown);
    loop {
        tokio::select! {
            () = &mut routes => unreachable!("Route watches run until shutdown"),
            signal = &mut shutdown => { signal?; break; }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            accepted = listener.accept() => {
                let Some((stream, peer)) = connection(accepted).await else { continue };
                // Accept over the limit too, and refuse at once: a request never waits in the
                // listen queue.
                let permit = Arc::clone(&permits).try_acquire_owned().ok();
                tasks.spawn(serve_connection(
                    stream, peer.ip(), Arc::clone(&front), permit, stop.subscribe(),
                ));
            }
        }
    }
    drop(listener);
    drain(tasks, stop).await;
    Ok(())
}

/// Stop accepting probes and close idle connections while active requests finish.
async fn drain(mut tasks: tokio::task::JoinSet<()>, stop: watch::Sender<()>) {
    drop(stop);
    let drain = async { while tasks.join_next().await.is_some() {} };
    if tokio::time::timeout(DRAIN_TIMEOUT, drain).await.is_err() {
        tasks.shutdown().await;
    }
}

/// Return an accepted connection, or wait a moment after an accept error.
async fn connection<T>(accepted: std::io::Result<T>) -> Option<T> {
    match accepted {
        Ok(connection) => Some(connection),
        Err(error) => {
            tracing::warn!(%error, "could not accept web connection");
            tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
            None
        }
    }
}

/// Accept the probe connections of `listener` until the task ends.
async fn serve_probes(listener: TcpListener, front: Arc<Front>, mut draining: watch::Receiver<()>) {
    let mut probes = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = draining.changed() => break,
            Some(_) = probes.join_next(), if !probes.is_empty() => {}
            accepted = listener.accept() => {
                if let Some((stream, _)) = connection(accepted).await {
                    probes.spawn(serve_health(stream, Arc::clone(&front)));
                }
            }
        }
    }
    drop(listener);
    while probes.join_next().await.is_some() {}
}

/// Report whether the route table can serve requests.
async fn serve_health(stream: tokio::net::TcpStream, front: Arc<Front>) {
    let releases = &front.releases;
    let service = service_fn(
        |request: hyper::Request<hyper::body::Incoming>| async move {
            let status = if request.uri().path() != HEALTH_PATH {
                StatusCode::NOT_FOUND
            } else if releases.ready().await {
                StatusCode::OK
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            Ok::<_, Infallible>(empty(status))
        },
    );
    if let Err(error) = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ_TIMEOUT)
        .keep_alive(false)
        .serve_connection(TokioIo::new(stream), service)
        .await
    {
        tracing::debug!(%error, "health connection closed");
    }
}

/// Serve one connection. Without a permit, refuse each request with 503 and
/// close the connection.
async fn serve_connection(
    stream: tokio::net::TcpStream,
    peer: IpAddr,
    front: Arc<Front>,
    permit: Option<OwnedSemaphorePermit>,
    mut draining: watch::Receiver<()>,
) {
    let admitted = permit.is_some();
    let browser = &browser::Connection::default();
    let stream = browser.wrap(stream);
    let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
        let front = Arc::clone(&front);
        async move {
            let mut response = if admitted {
                match respond(
                    &front.web,
                    &front.releases,
                    &front.proxy,
                    &front.identity_password_url,
                    peer,
                    front.trusted_proxy_hops,
                    request,
                )
                .await
                {
                    Ok(response) => response,
                    Err(error) => {
                        tracing::warn!(%error, "edge request failed");
                        boxed(empty(StatusCode::BAD_GATEWAY))
                    }
                }
            } else {
                boxed(empty(StatusCode::SERVICE_UNAVAILABLE))
            };
            browser.response(&response);
            response_headers(&mut response);
            Ok::<_, Infallible>(response)
        }
    });
    let connection = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ_TIMEOUT)
        .keep_alive(admitted)
        .serve_connection(TokioIo::new(stream), service);
    tokio::pin!(connection);
    let result = tokio::select! {
        result = &mut connection => result,
        _ = draining.changed() => {
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(error) = result {
        tracing::debug!(%error, "web connection closed");
    }
    drop(permit);
}

#[cfg(test)]
mod tests {
    use super::*;
    use object_store::memory::InMemory;

    #[test]
    fn web_bucket_accepts_s3_and_gcs() -> anyhow::Result<()> {
        assert_eq!(parse_bucket("s3://wamn-web")?, Some(("s3", "wamn-web")));
        assert_eq!(parse_bucket("gs://wamn-web")?, Some(("gs", "wamn-web")));
        assert_eq!(parse_bucket("")?, None);
        for setting in ["https://wamn-web", "wamn-web", "s3://", "gs://bucket/path"] {
            assert!(parse_bucket(setting).is_err(), "accepted {setting:?}");
        }
        Ok(())
    }

    #[test]
    fn web_settings_validate_connection_renewal() {
        let mut settings = serde_json::json!({
            "platform_domain": "example.test",
            "bucket": "",
            "identity_password_url": "https://identity.example.test",
            "trusted_proxy_hops": 0,
        });
        let defaults: WebConfig = serde_json::from_value(settings.clone()).unwrap();
        assert_eq!(defaults.upstream_connection_renewal_seconds, 3);
        assert_eq!(defaults.max_streams.get(), 512);
        settings["max_streams"] = 0.into();
        assert!(serde_json::from_value::<WebConfig>(settings.clone()).is_err());
        settings["max_streams"] = 12.into();
        let config: WebConfig = serde_json::from_value(settings.clone()).unwrap();
        assert_eq!(config.max_streams.get(), 12);
        for seconds in [1, 4] {
            settings["upstream_connection_renewal_seconds"] = seconds.into();
            let config: WebConfig = serde_json::from_value(settings.clone()).unwrap();
            assert_eq!(config.upstream_connection_renewal_seconds, seconds);
        }
        for invalid in [
            serde_json::json!(-1),
            serde_json::json!(0),
            serde_json::json!(5),
            serde_json::json!(2.5),
            serde_json::json!("5"),
            serde_json::json!(null),
        ] {
            settings["upstream_connection_renewal_seconds"] = invalid;
            assert!(
                serde_json::from_str::<WebConfig>(&settings.to_string()).is_err(),
                "accepted renewal value {}",
                settings["upstream_connection_renewal_seconds"]
            );
        }
    }

    #[test]
    fn control_paths_follow_the_declared_authority() {
        let org = "acme".parse().unwrap();
        let domain = "example.test".parse().unwrap();
        for (_, attachment) in HostRouteSet::Control.attachments() {
            let uri = attachment.path().unwrap().parse().unwrap();
            assert_eq!(
                platform_action(PublicHost::Management, &org, &domain, &uri),
                PlatformAction::Proxy,
                "{uri}"
            );
            let expected = if attachment.route.authority == wamn_routes::HostRouteAuthority::Member
            {
                PlatformAction::Proxy
            } else {
                PlatformAction::Missing
            };
            assert_eq!(
                platform_action(PublicHost::Application, &org, &domain, &uri),
                expected,
                "{uri}"
            );
        }
    }

    #[test]
    fn platform_pages_callbacks_and_redirects_follow_the_public_host() {
        use PlatformAction::{Missing, Page, Proxy, Redirect};
        use PublicHost::{Application, Management};

        let org = "acme".parse().unwrap();
        let domain = "example.test".parse().unwrap();
        let action = |host, uri: &str| platform_action(host, &org, &domain, &uri.parse().unwrap());
        for host in [Management, Application] {
            for path in [
                "/invite",
                "/recover",
                "/reset",
                "/config.json",
                "/platform-ui/sha256-abc/index.js",
            ] {
                assert_eq!(action(host, path), Page, "{path}");
            }
            assert_eq!(action(host, "/password/session"), Proxy);
            assert_eq!(action(host, "/api/wamn_control/control/mine"), Missing);
            assert_eq!(action(host, "/wamn_control/unknown"), Missing);
        }
        assert_eq!(action(Management, "/oauth/callback?code=a"), Page);
        assert_eq!(action(Application, "/oauth/callback?code=a"), Missing);
        assert_eq!(action(Application, "/"), Page);
        assert_eq!(
            action(Management, "/?a=b"),
            Redirect("/urn:wamn:org:acme?a=b".into())
        );
        for path in ["/urn:wamn:org:acme", "/urn:wamn:org:acme/projects?a=b%2Fc"] {
            assert_eq!(action(Management, path), Page);
            assert_eq!(
                action(Application, path),
                Redirect(format!("https://mgmt.acme.example.test{path}"))
            );
        }
        assert_eq!(action(Application, "/urn:wamn:org:acme2"), Page);
    }

    fn row(digit: char) -> LiveRelease {
        let org = "acme".parse().unwrap();
        let project = "shop".parse().unwrap();
        let app = "stock".parse().unwrap();
        LiveRelease {
            upstream_host: "release-http.acme--dev.svc.cluster.local".into(),
            org,
            mount: Some(wamn_registry::name::app_mount(&project, &app)),
            release: Arc::new(wamn_kubernetes::web_release::ReleaseAnnotation {
                project: Some(project),
                app: Some(app),
                digest: wamn_digest::bytes_sha256(b"release"),
                platform_ui: None,
            }),
            client: Some(wamn_registry::configuration::Client {
                package: "app".parse().unwrap(),
                web: wamn_digest::bytes_sha256(digit.to_string().as_bytes()),
            }),
        }
    }

    fn browser_connection(
        proxy: Arc<Proxy>,
        address: SocketAddr,
    ) -> (
        tokio::io::DuplexStream,
        tokio::task::JoinHandle<Result<(), hyper::Error>>,
    ) {
        let mut route = row('a');
        route.upstream_host = address.to_string();
        let (browser, web) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            let connection = browser::Connection::default();
            let web = connection.wrap(web);
            let service = service_fn(|request: hyper::Request<hyper::body::Incoming>| async {
                let path = upstream_path(request.uri().path(), route.release.app.as_ref().unwrap())
                    .unwrap();
                let response = proxy_upstream(
                    &route,
                    request,
                    &proxy,
                    "dev.acme.example.test",
                    (std::net::Ipv4Addr::LOCALHOST.into(), 0),
                    path,
                    "https://identity.example",
                )
                .await?;
                connection.response(&response);
                Ok::<_, anyhow::Error>(response)
            });
            hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(web), service)
                .await
        });
        (browser, server)
    }

    async fn request_updates(
        proxy: Arc<Proxy>,
        address: SocketAddr,
    ) -> (
        Response<hyper::body::Incoming>,
        tokio::task::JoinHandle<Result<(), hyper::Error>>,
    ) {
        let (browser, _server) = browser_connection(proxy, address);
        let (mut client, connection) = hyper::client::conn::http1::handshake(TokioIo::new(browser))
            .await
            .unwrap();
        let driver = tokio::spawn(connection);
        let request = hyper::Request::builder()
            .uri("/api/updates?query=a&query=b")
            .header(HOST, "dev.acme.example.test")
            .body(Full::<Bytes>::default())
            .unwrap();
        (client.send_request(request).await.unwrap(), driver)
    }

    async fn accept_request(listener: &TcpListener) -> (tokio::net::TcpStream, String) {
        use tokio::io::AsyncBufReadExt as _;

        let (host, _) = listener.accept().await.unwrap();
        let mut host = tokio::io::BufReader::new(host);
        let mut line = String::new();
        host.read_line(&mut line).await.unwrap();
        (host.into_inner(), line)
    }

    async fn open_updates(
        proxy: &Arc<Proxy>,
        listener: &TcpListener,
    ) -> (
        hyper::body::Incoming,
        tokio::task::JoinHandle<Result<(), hyper::Error>>,
        tokio::net::TcpStream,
    ) {
        use tokio::io::AsyncWriteExt as _;

        let request = request_updates(Arc::clone(proxy), listener.local_addr().unwrap());
        let upstream = async {
            let (mut host, line) = accept_request(listener).await;
            assert!(line.starts_with("GET /api/stock/updates?query=a&query=b "));
            host.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: first\n\n").await.unwrap();
            host
        };
        let ((response, driver), host) = tokio::join!(request, upstream);
        let mut body = response.into_body();
        read_event(&mut body, b"data: first\n\n").await;
        (body, driver, host)
    }

    async fn read_event(body: &mut hyper::body::Incoming, mut expected: &[u8]) {
        while !expected.is_empty() {
            let frame = body.frame().await.unwrap().unwrap();
            expected = expected
                .strip_prefix(frame.data_ref().unwrap().as_ref())
                .unwrap();
        }
    }

    async fn stalled_response(
        path: &str,
    ) -> (
        tokio::io::DuplexStream,
        tokio::task::JoinHandle<Result<(), hyper::Error>>,
        tokio::net::TcpStream,
        Arc<Proxy>,
    ) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = Arc::new(
            configured_proxy(
                include_bytes!("fixtures/rollout-ca.pem"),
                Duration::from_secs(3),
                NonZeroUsize::MIN,
                |_| ServiceAddress::Unknown,
            )
            .unwrap(),
        );
        let (mut browser, server) =
            browser_connection(Arc::clone(&proxy), listener.local_addr().unwrap());
        browser
            .write_all(
                format!("GET {path} HTTP/1.1\r\nHost: dev.acme.example.test\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
        let (mut host, _) = accept_request(&listener).await;
        host.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        host.write_all(&vec![b'x'; 32768]).await.unwrap();
        // Leave more than a browser buffer of data waiting in the proxy.
        browser.read_exact(&mut [0; 4096]).await.unwrap();
        tokio::time::pause();
        tokio::task::yield_now().await;
        (browser, server, host, proxy)
    }

    #[tokio::test]
    async fn stalled_updates_release_upstream_and_permit() {
        use tokio::io::AsyncReadExt as _;

        let (_browser, mut server, mut host, proxy) = stalled_response("/api/updates").await;
        assert_eq!(proxy.streams.available_permits(), 0);
        assert!(
            tokio::time::timeout(Duration::from_secs(29), &mut server)
                .await
                .is_err()
        );
        let result = tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
        assert!(result.is_err());
        assert_eq!(proxy.streams.available_permits(), 1);
        tokio::time::resume();
        tokio::time::timeout(Duration::from_secs(5), host.read_to_end(&mut Vec::new()))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn slow_updates_reader_restarts_timeout() {
        use tokio::io::AsyncReadExt as _;

        let (mut browser, mut server, _host, _proxy) = stalled_response("/api/updates").await;
        for _ in 0..3 {
            assert!(
                tokio::time::timeout(Duration::from_secs(25), &mut server)
                    .await
                    .is_err()
            );
            browser.read_u8().await.unwrap();
        }
    }

    #[tokio::test]
    async fn stalled_download_stays_open() {
        let (_browser, server, _host, _proxy) = stalled_response("/api/files/download").await;
        assert!(
            tokio::time::timeout(Duration::from_secs(61), server)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn updates_arrive_before_completion_and_after_sixty_seconds() {
        use tokio::io::AsyncWriteExt as _;

        tokio::time::timeout(Duration::from_secs(90), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = Arc::new(
                proxy(
                    include_bytes!("fixtures/rollout-ca.pem"),
                    Duration::from_secs(3),
                )
                .unwrap(),
            );
            let (mut browser, _driver, mut host) = open_updates(&proxy, &listener).await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(61)).await;
            tokio::time::resume();
            host.write_all(b"data: later\n\n").await.unwrap();
            read_event(&mut browser, b"data: later\n\n").await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn update_limit_releases_on_disconnect() {
        use tokio::io::AsyncWriteExt as _;

        tokio::time::timeout(Duration::from_secs(10), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = Arc::new(
                configured_proxy(
                    include_bytes!("fixtures/rollout-ca.pem"),
                    Duration::from_secs(3),
                    NonZeroUsize::MIN,
                    |_| ServiceAddress::Unknown,
                )
                .unwrap(),
            );
            let (_body, driver, mut host) = open_updates(&proxy, &listener).await;
            let request = request_updates(Arc::clone(&proxy), listener.local_addr().unwrap());
            let (refused, _) = tokio::select! {
                _ = listener.accept() => panic!("forwarded an excess stream"),
                response = request => response,
            };
            assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
            driver.abort();
            let _ = driver.await;
            let _ = host.write_all(b":\n\n").await;
            drop(proxy.streams.acquire().await.unwrap());
            let _ = open_updates(&proxy, &listener).await;
        })
        .await
        .unwrap();
    }

    #[test]
    fn mounted_native_paths_use_the_workload_paths_and_reverse_their_locations() {
        let row = row('a');
        for (public, native) in [
            ("/api/updates", "/api/stock/updates"),
            ("/api/updates-x", "/updates-x"),
            ("/api/files", "/api/stock/files"),
            ("/api/files/object", "/api/stock/files/object"),
            ("/api/flow/receive", "/api/stock/flow/receive"),
            ("/api/health", "/api/health"),
            ("/api/files-report", "/files-report"),
            ("/api/flowchart", "/flowchart"),
            ("/api/health/history", "/health/history"),
            ("/api/widget/list", "/widget/list"),
        ] {
            assert_eq!(
                upstream_path(public, row.release.app.as_ref().unwrap()).as_deref(),
                Some(native)
            );
            let location = format!("http://{}{native}?key=a%2Fb#part", row.upstream_host);
            let mounted = format!("/shop/stock{public}?key=a%2Fb#part");
            assert_eq!(
                public_location(&location, &row, false).as_deref(),
                Some(mounted.as_str())
            );
        }
        assert_eq!(
            public_location("/api/stock/files/object", &row, false).as_deref(),
            Some("/shop/stock/api/files/object")
        );
        let location = format!(
            "http://{}:80/api/stock/flow/receive",
            row.upstream_host.to_ascii_uppercase()
        );
        assert_eq!(
            public_location(&location, &row, false).as_deref(),
            Some("/shop/stock/api/flow/receive")
        );
        for location in [
            "https://example.net/path",
            "//example.net/path",
            "http://release-http.acme--dev.svc.cluster.local.example.net/path",
        ] {
            assert!(
                public_location(location, &row, false).is_none(),
                "{location}"
            );
        }
    }

    async fn put(store: &InMemory, root: &str, file: &str, bytes: &'static str) {
        store
            .put(
                &format!("{root}/{file}").into(),
                Bytes::from_static(bytes.as_bytes()).into(),
            )
            .await
            .unwrap();
    }

    async fn body(response: Response<Full<Bytes>>) -> Bytes {
        response.into_body().collect().await.unwrap().to_bytes()
    }

    #[tokio::test]
    async fn app_entry_and_deep_link_resolve_relative_assets_at_the_mount() {
        let store = Arc::new(InMemory::new());
        let web = Web {
            store: Some(Arc::<InMemory>::clone(&store)),
        };
        let domain = "example.test".parse().unwrap();
        let row = row('a');
        let root = web_root(&row).unwrap();
        put(
            &store,
            &root,
            "index.html",
            r#"<!doctype html><head><!--wamn-app-base--><script src="./assets/entry.js"></script></head>"#,
        )
        .await;
        put(&store, &root, "assets/entry.js", "export {}").await;
        put(&store, &root, "sw.js", "self.skipWaiting()").await;
        for path in ["/", "/orders/a%2Fb/edit"] {
            let response = web.answer(&row, path, &Method::GET, &domain).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!response.headers().contains_key(CONTENT_SECURITY_POLICY));
            let bytes = body(response).await;
            let html = std::str::from_utf8(&bytes).unwrap();
            assert!(html.contains(r#"<base href="/shop/stock/"><script src="./assets/entry.js">"#));
        }
        for (path, expected) in [
            ("/assets/entry.js", "export {}"),
            ("/sw.js", "self.skipWaiting()"),
        ] {
            let asset = web.answer(&row, path, &Method::GET, &domain).await.unwrap();
            assert_eq!(asset.status(), StatusCode::OK);
            assert_eq!(body(asset).await, expected);
        }
        assert_eq!(
            web.answer(&row, "/assets/%2e%2e/entry.js", &Method::GET, &domain)
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn web_only_apply_changes_the_bundle_and_config_but_keeps_the_release() {
        let store = Arc::new(InMemory::new());
        let web = Web {
            store: Some(Arc::<InMemory>::clone(&store)),
        };
        let domain = "example.test".parse().unwrap();
        let first = row('a');
        let second = row('b');
        assert_ne!(web_root(&first).unwrap(), web_root(&second).unwrap());
        for row in [&first, &second] {
            let response = web
                .answer(row, "/config.json", &Method::GET, &domain)
                .await
                .unwrap();
            assert_eq!(response.headers()[CACHE_CONTROL], "no-cache");
            let config: serde_json::Value = serde_json::from_slice(&body(response).await).unwrap();
            assert_eq!(config["org"], serde_json::json!(row.org));
            assert_eq!(config["org_host"], org_host(&row.org, &domain));
            assert_eq!(config["project"], serde_json::json!(row.release.project));
            assert_eq!(config["release"], serde_json::json!(first.release.digest));
            assert_eq!(
                config["web"],
                serde_json::json!(row.client.as_ref().unwrap().web)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_allows_work_to_finish_and_cancels_stalled_connections() {
        let (stop, mut draining) = watch::channel(());
        let mut tasks = tokio::task::JoinSet::new();
        let (finished, response) = tokio::sync::oneshot::channel();
        tasks.spawn(async move {
            let _ = draining.changed().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            finished.send(()).unwrap();
        });
        let stalled = tasks.spawn(std::future::pending());
        let start = tokio::time::Instant::now();
        drain(tasks, stop).await;
        response.await.unwrap();
        assert!(stalled.is_finished());
        assert_eq!(start.elapsed(), DRAIN_TIMEOUT);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn health_and_routes_return_503_until_discovery() {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
        // No Kubernetes API answers, so the route table never finishes loading.
        let api =
            KubernetesApi::from_config(kube::Config::new("http://127.0.0.1:1".parse().unwrap()))
                .unwrap();
        let front = Arc::new(Front {
            web: Web { store: None },
            releases: Releases::new(api, "example.test".parse().unwrap()),
            proxy: proxy(
                include_bytes!("fixtures/rollout-ca.pem"),
                Duration::from_secs(3),
            )
            .unwrap(),
            identity_password_url: "https://localhost".into(),
            trusted_proxy_hops: 0,
        });
        let listener = listen(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        let health = listen(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        let (address, health_address) =
            (listener.local_addr().unwrap(), health.local_addr().unwrap());
        let edge = tokio::spawn(run(
            listener,
            health,
            front,
            MAX_CONNECTIONS,
            std::future::pending(),
        ));
        tokio::time::timeout(Duration::from_secs(5), async {
            let probe = tokio::task::spawn_blocking(move || probe(health_address));
            assert_eq!(probe.await.unwrap().unwrap(), 503);
            for (host, path) in [
                ("dev.acme.example.test", "/config.json"),
                ("acme.example.test", "/shop/stock/api/health"),
            ] {
                let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
                let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
                stream.write_all(request.as_bytes()).await.unwrap();
                let mut line = String::new();
                tokio::io::BufReader::new(stream)
                    .read_line(&mut line)
                    .await
                    .unwrap();
                assert_eq!(line.split(' ').nth(1), Some("503"), "{path}");
            }
        })
        .await
        .expect("answer health and route requests before discovery");
        edge.abort();
    }

    /// Serve empty Namespace and Service lists and hold every watch open, so
    /// that the route table is ready and every route is missing.
    async fn empty_cluster() -> KubernetesApi {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let service = service_fn(
                    |request: hyper::Request<hyper::body::Incoming>| async move {
                        if request
                            .uri()
                            .query()
                            .unwrap_or_default()
                            .contains("watch=true")
                        {
                            std::future::pending::<()>().await;
                        }
                        let list = r#"{"metadata":{"resourceVersion":"1"},"items":[]}"#;
                        Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(
                            list.as_bytes(),
                        ))))
                    },
                );
                tokio::spawn(
                    hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service),
                );
            }
        });
        KubernetesApi::from_config(kube::Config::new(
            format!("http://{address}").parse().unwrap(),
        ))
        .unwrap()
    }

    /// Send one GET on a new connection from a blocking thread, as the kubelet
    /// probe does, and return its status within one second.
    fn probe(address: SocketAddr) -> std::io::Result<u16> {
        use std::io::{BufRead as _, Write as _};
        let mut stream = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.write_all(format!("GET {HEALTH_PATH} HTTP/1.1\r\nHost: edge\r\n\r\n").as_bytes())?;
        let mut line = String::new();
        std::io::BufReader::new(stream).read_line(&mut line)?;
        Ok(line
            .split(' ')
            .nth(1)
            .and_then(|status| status.parse().ok())
            .unwrap_or_default())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn over_the_connection_limit_health_answers_and_requests_are_refused_at_once() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
        const LIMIT: usize = 256;
        const LOAD: usize = 2000;
        const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: dev.acme.example.test\r\n\r\n";

        // Run the edge on its own runtime with the 4 workers of a platform node,
        // as its own process does.
        let api = empty_cluster().await;
        let (bound, address) = std::sync::mpsc::channel();
        let (shutdown, stopped) = tokio::sync::oneshot::channel::<()>();
        let edge = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let front = Arc::new(Front {
                    web: Web { store: None },
                    releases: Releases::new(api, "example.test".parse().unwrap()),
                    proxy: proxy(
                        include_bytes!("fixtures/rollout-ca.pem"),
                        Duration::from_secs(3),
                    )
                    .unwrap(),
                    identity_password_url: "https://localhost".into(),
                    trusted_proxy_hops: 0,
                });
                let listener = listen(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
                let health = listen(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
                bound
                    .send((listener.local_addr().unwrap(), health.local_addr().unwrap()))
                    .unwrap();
                let limit = NonZeroUsize::new(LIMIT).unwrap();
                let shutdown = async { stopped.await.ok().map_or(Ok(()), Ok) };
                run(listener, health, front, limit, shutdown).await
            })
        });
        let (address, health) = address.recv().unwrap();
        let status = |line: &str| line.split(' ').nth(1).map(str::to_owned);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
                stream.write_all(REQUEST).await.unwrap();
                let mut line = String::new();
                tokio::io::BufReader::new(stream)
                    .read_line(&mut line)
                    .await
                    .unwrap();
                if status(&line).as_deref() == Some("404") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("load the empty route table");

        let stop = Arc::new(AtomicBool::new(false));
        let prober = std::thread::spawn({
            let stop = Arc::clone(&stop);
            move || {
                while !stop.load(Ordering::Relaxed) {
                    assert_eq!(probe(health).expect("health answer"), 200);
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });
        let (answers, mut answered) = tokio::sync::mpsc::unbounded_channel();
        let (release, held) = tokio::sync::watch::channel(());
        let mut load = tokio::task::JoinSet::new();
        for _ in 0..LOAD {
            let (answers, mut held) = (answers.clone(), held.clone());
            load.spawn(async move {
                let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
                stream.write_all(REQUEST).await.unwrap();
                let mut stream = tokio::io::BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                answers.send(status(&line)).unwrap();
                // Keep a served connection open, so that it keeps its place in the limit.
                held.changed().await.ok();
            });
        }
        let mut served = 0;
        tokio::time::timeout(Duration::from_secs(30), async {
            for _ in 0..LOAD {
                match answered.recv().await.unwrap().as_deref() {
                    Some("404") => served += 1,
                    Some("503") => {}
                    other => panic!("unexpected answer {other:?}"),
                }
            }
        })
        .await
        .expect("answer every request within 30 seconds");
        // Every served connection is still open: probe the health path at the limit.
        for _ in 0..10 {
            assert_eq!(
                tokio::task::spawn_blocking(move || probe(health))
                    .await
                    .unwrap()
                    .unwrap(),
                200
            );
        }
        stop.store(true, Ordering::Relaxed);
        prober.join().unwrap();
        assert!(
            (1..=LIMIT).contains(&served),
            "served {served} with the limit {LIMIT}"
        );
        release.send(()).unwrap();
        load.join_all().await;
        shutdown.send(()).unwrap();
        edge.join().unwrap().unwrap();
    }

    #[tokio::test]
    async fn platform_digest_selects_the_ui_and_unknown_paths_do_not_escape_it() {
        let store = Arc::new(InMemory::new());
        let web = Web {
            store: Some(Arc::<InMemory>::clone(&store)),
        };
        let domain = "example.test".parse().unwrap();
        let control = |pin: &[u8]| LiveRelease {
            upstream_host: "c-acme-http.acme.svc.cluster.local".into(),
            org: "acme".parse().unwrap(),
            mount: None,
            client: None,
            release: Arc::new(wamn_kubernetes::web_release::ReleaseAnnotation {
                digest: wamn_digest::bytes_sha256(b"control"),
                project: None,
                app: None,
                platform_ui: Some(wamn_digest::bytes_sha256(pin)),
            }),
        };
        let row = control(b"platform");
        let root = web_root(&row).unwrap();
        put(&store, &root, "index.html", "platform").await;
        let config = web
            .answer(&row, "/config.json", &Method::GET, &domain)
            .await
            .unwrap();
        assert!(!config.headers().contains_key(CONTENT_SECURITY_POLICY));
        let config: serde_json::Value = serde_json::from_slice(&body(config).await).unwrap();
        assert_eq!(config["org"], row.org.as_str());
        assert!(config.get("project").is_none());
        let new = control(b"new platform");
        let new_root = web_root(&new).unwrap();
        assert_ne!(root, new_root);
        put(&store, &new_root, "index.html", "new platform").await;
        for (path, cache, policy) in [
            ("/", "no-cache", "same-origin"),
            ("/oauth/callback", "no-store", "no-referrer"),
        ] {
            let mut page = web.answer(&new, path, &Method::GET, &domain).await.unwrap();
            response_headers(&mut page);
            assert_eq!(page.headers()[CACHE_CONTROL], cache);
            assert_eq!(page.headers()["referrer-policy"], policy);
            assert_eq!(page.headers()[CONTENT_SECURITY_POLICY], PLATFORM_CSP);
            assert_eq!(body(page).await, "new platform");
        }
        for (path, status) in [
            ("/urn:wamn:org:acme/projects/shop/%65nvs", StatusCode::OK),
            ("/assets/missing.js", StatusCode::NOT_FOUND),
            ("/assets/../config.json", StatusCode::BAD_REQUEST),
            ("/clients/other/file", StatusCode::NOT_FOUND),
        ] {
            assert_eq!(
                web.answer(&row, path, &Method::GET, &domain)
                    .await
                    .unwrap()
                    .status(),
                status
            );
        }
        assert_eq!(
            web.answer(&row, "/", &Method::POST, &domain)
                .await
                .unwrap()
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
}
