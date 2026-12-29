//! Dispatch requests on HTTP/1 connections with a limit on age and idle count.

use std::future::poll_fn;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use hyper::body::Incoming;
use hyper::client::conn::http1::{self, SendRequest};
use hyper::http::uri::{Authority, Scheme};
use hyper::{Method, Request, Response, Uri, Version};
use tokio::time::{Instant, timeout, timeout_at};
use tower_service::Service as _;
use tracing::Instrument as _;

use crate::{ProxyBody, ServiceAddress, TlsConnector};

#[cfg(test)]
#[path = "rollout_tests.rs"]
mod rollout_tests;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const CONNECT_RETRY_DELAY: Duration = Duration::from_secs(1);
const CONNECT_RETRIES: usize = 2;
const MAX_IDLE_CONNECTIONS: usize = 32;

#[derive(Clone, Copy)]
pub(super) enum Destination {
    Host,
    Control,
    Identity,
}

impl Destination {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Control => "control",
            Self::Identity => "identity",
        }
    }
}

type Origin = (Scheme, Authority);
type IdleConnections = Mutex<Vec<IdleConnection>>;

pub(super) struct Proxy {
    pub(super) streams: Arc<tokio::sync::Semaphore>,
    connector: TlsConnector,
    address: Box<dyn Fn(&str) -> ServiceAddress + Send + Sync>,
    renewal: Duration,
    idle: Arc<IdleConnections>,
}

struct UpstreamConnection {
    sender: SendRequest<ProxyBody>,
    expires_at: Instant,
}

struct IdleConnection {
    origin: Origin,
    connection: UpstreamConnection,
}

pub(super) struct Lease {
    idle: Arc<IdleConnections>,
    entry: IdleConnection,
}

impl Proxy {
    pub(super) fn new(
        connector: TlsConnector,
        renewal: Duration,
        max_streams: std::num::NonZeroUsize,
        address: impl Fn(&str) -> ServiceAddress + Send + Sync + 'static,
    ) -> Self {
        let idle = Arc::new(IdleConnections::default());
        let cache = Arc::downgrade(&idle);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(renewal).await;
                let Some(cache) = cache.upgrade() else {
                    break;
                };
                let now = Instant::now();
                cache.lock().expect("upstream pool lock").retain(|entry| {
                    entry.connection.expires_at > now && !entry.connection.sender.is_closed()
                });
            }
        });
        Self {
            streams: Arc::new(tokio::sync::Semaphore::new(max_streams.get())),
            connector,
            address: Box::new(address),
            renewal,
            idle,
        }
    }

    pub(super) async fn request(
        &self,
        mut request: Request<ProxyBody>,
        destination: Destination,
    ) -> anyhow::Result<(Response<Incoming>, Lease)> {
        let connect = request.method() == Method::CONNECT;
        if connect && request.version() == Version::HTTP_10 {
            anyhow::bail!("CONNECT requires HTTP/1.1 or later");
        }

        let uri = std::mem::take(request.uri_mut()).into_parts();
        let origin = (
            uri.scheme.context("upstream URI has no scheme")?,
            uri.authority.context("upstream URI has no authority")?,
        );
        *request.uri_mut() = if connect {
            // The CONNECT target and the pool key both own the authority.
            Uri::from(origin.1.clone())
        } else {
            uri.path_and_query.map_or_else(Uri::default, Uri::from)
        };

        loop {
            let idle = self.take_idle(&origin);
            let reused = idle.is_some();
            let mut connection = match idle {
                Some(connection) => connection,
                None => self.dial(&origin, destination).await?,
            };
            match timeout_at(connection.expires_at, connection.sender.ready()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) if !reused => return Err(error).context("upstream handshake"),
                _ => continue,
            }
            // Readiness can coincide with expiry. Check age before queueing.
            if Instant::now() >= connection.expires_at {
                continue;
            }
            let result = connection
                .sender
                .try_send_request(request)
                .instrument(tracing::info_span!("wamn.edge.first_byte"))
                .await;
            match result {
                Ok(response) => {
                    let lease = Lease {
                        idle: Arc::clone(&self.idle),
                        entry: IdleConnection { origin, connection },
                    };
                    return Ok((response, lease));
                }
                Err(mut error) => match error.take_message() {
                    Some(unsent) if reused => request = unsent,
                    _ => return Err(error.into_error()).context("send upstream request"),
                },
            }
        }
    }

    fn take_idle(&self, origin: &Origin) -> Option<UpstreamConnection> {
        let mut idle = self.idle.lock().expect("upstream pool lock");
        let now = Instant::now();
        idle.retain(|entry| {
            entry.connection.expires_at > now && !entry.connection.sender.is_closed()
        });
        let index = idle
            .iter()
            .rposition(|entry| &entry.origin == origin && entry.connection.sender.is_ready())?;
        Some(idle.swap_remove(index).connection)
    }

    async fn dial(
        &self,
        (scheme, authority): &Origin,
        destination: Destination,
    ) -> anyhow::Result<UpstreamConnection> {
        let uri = Uri::builder()
            .scheme(scheme.clone())
            .authority(authority.clone())
            .path_and_query("/")
            .build()
            .context("build upstream origin URI")?;
        let mut connector = self.connector.clone();
        let mut retries = CONNECT_RETRIES;
        let (io, expires_at) = async {
            loop {
                let result = timeout(CONNECT_TIMEOUT, async {
                    poll_fn(|cx| connector.poll_ready(cx)).await?;
                    let expires_at = Instant::now() + self.renewal;
                    connector.call(uri.clone()).await.map(|io| (io, expires_at))
                })
                .await;
                let error = match result {
                    Ok(Ok(connection)) => break Ok(connection),
                    Ok(Err(error)) => error,
                    Err(elapsed) => std::io::Error::from(elapsed).into(),
                };
                // Inspect the connector error before anyhow wraps its outer type.
                let error_type = anyhow::Chain::new(error.as_ref())
                    .find_map(|cause| cause.downcast_ref::<std::io::Error>())
                    .map_or(std::io::ErrorKind::Other, std::io::Error::kind);
                tracing::warn!(
                    upstream = destination.label(),
                    ?error_type,
                    "upstream connection failed"
                );
                // A lost host can stay listed until the operator detects the loss.
                // Allow extra time for host timeouts until we know there is no address.
                let wait_for_host = matches!(
                    (destination, error_type),
                    (Destination::Host, std::io::ErrorKind::TimedOut)
                ) && (self.address)(authority.host()) != ServiceAddress::Absent;
                if !wait_for_host {
                    if retries == 0 {
                        break Err(anyhow::Error::from_boxed(error));
                    }
                    retries -= 1;
                }
                tokio::time::sleep(CONNECT_RETRY_DELAY).await;
            }
        }
        .instrument(tracing::info_span!("wamn.edge.connect"))
        .await
        .context("connect to upstream")?;
        let (sender, connection) = http1::handshake(io).await.context("upstream handshake")?;
        tokio::spawn(connection.with_upgrades());
        Ok(UpstreamConnection { sender, expires_at })
    }
}

impl Lease {
    pub(super) fn reuse(self) {
        let connection = &self.entry.connection;
        let mut idle = self.idle.lock().expect("upstream pool lock");
        if Instant::now() < connection.expires_at
            && !connection.sender.is_closed()
            && idle.len() < MAX_IDLE_CONNECTIONS
        {
            idle.push(self.entry);
        }
    }
}
