//! Serve the reader's replication health to Kubernetes.

use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use http_body_util::Empty;
use hyper::body::Bytes;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

use crate::replication::{Progress, ReplicationSource};

const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);
// Allow three times the 30-second restart check and time for bursts to settle.
const PROGRESS_TIMEOUT: Duration = Duration::from_secs(90);

/// The session and progress state used by the HTTP probes.
#[derive(Debug, Default)]
pub struct Probes {
    /// Whether the active replication session completed its restart check.
    pub session_open: AtomicBool,
    progress: OnceLock<Arc<Progress>>,
}

impl Probes {
    /// Track the source for this reader process.
    pub fn track(&self, source: &ReplicationSource) {
        self.progress.get_or_init(|| Arc::clone(source.progress()));
    }
}

pub(super) struct SessionReadiness<'a>(pub(super) &'a AtomicBool);

impl Drop for SessionReadiness<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// Serve `GET /readyz` and `GET /livez` while the listener is active.
pub async fn serve(listener: TcpListener, probes: Arc<Probes>) -> ! {
    loop {
        let (socket, _) = match listener.accept().await {
            Ok(connection) => connection,
            Err(error) => {
                tracing::warn!(%error, "could not accept CDC probe connection");
                tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                continue;
            }
        };
        let probes = Arc::clone(&probes);
        tokio::spawn(async move {
            let service = service_fn(|request| {
                let status = status(&request, &probes);
                async move {
                    let mut response = Response::new(Empty::<Bytes>::new());
                    *response.status_mut() = status;
                    Ok::<_, Infallible>(response)
                }
            });
            let connection = http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(socket), service);
            let _ = tokio::time::timeout(Duration::from_secs(5), connection).await;
        });
    }
}

fn status<B>(request: &Request<B>, probes: &Probes) -> StatusCode {
    let open = probes.session_open.load(Ordering::Relaxed);
    // A reader parked for capture-gap recovery stays live.
    let stalled = open
        && probes
            .progress
            .get()
            .is_some_and(|progress| progress.stalled(PROGRESS_TIMEOUT));
    match (request.method(), request.uri().path()) {
        (&Method::GET, "/readyz") if open && !stalled => StatusCode::OK,
        (&Method::GET, "/livez") if !stalled => StatusCode::OK,
        (&Method::GET, "/readyz" | "/livez") => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::NOT_FOUND,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_follows_the_session() {
        let request = Request::get("/readyz").body(()).unwrap();
        let probes = Probes::default();
        assert_eq!(status(&request, &probes), StatusCode::SERVICE_UNAVAILABLE);
        {
            let _readiness = SessionReadiness(&probes.session_open);
            probes.session_open.store(true, Ordering::Relaxed);
            assert_eq!(status(&request, &probes), StatusCode::OK);
        }
        assert_eq!(status(&request, &probes), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test(start_paused = true)]
    async fn probes_fail_on_a_stall_and_recover_on_confirmation() {
        let probes = Probes::default();
        let progress = probes
            .progress
            .get_or_init(|| Arc::new(Progress::default()));
        let ready = Request::get("/readyz").body(()).unwrap();
        let live = Request::get("/livez").body(()).unwrap();
        let one_second = Duration::from_secs(1);
        let almost_timeout = PROGRESS_TIMEOUT
            .checked_sub(one_second)
            .expect("the progress timeout exceeds one second");

        progress.receive(10);
        tokio::time::advance(PROGRESS_TIMEOUT).await;
        assert_eq!(status(&ready, &probes), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(status(&live, &probes), StatusCode::OK);

        progress.confirm(10);
        probes.session_open.store(true, Ordering::Relaxed);
        tokio::time::advance(PROGRESS_TIMEOUT).await;
        assert_eq!(status(&ready, &probes), StatusCode::OK);
        assert_eq!(status(&live, &probes), StatusCode::OK);

        progress.receive(20);
        tokio::time::advance(almost_timeout).await;
        assert_eq!(status(&ready, &probes), StatusCode::OK);
        assert_eq!(status(&live, &probes), StatusCode::OK);

        progress.receive(30);
        progress.confirm(10);
        tokio::time::advance(one_second).await;
        assert_eq!(status(&ready, &probes), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(status(&live, &probes), StatusCode::SERVICE_UNAVAILABLE);

        progress.confirm(20);
        assert_eq!(status(&ready, &probes), StatusCode::OK);
        assert_eq!(status(&live, &probes), StatusCode::OK);

        tokio::time::advance(PROGRESS_TIMEOUT).await;
        assert_eq!(status(&ready, &probes), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(status(&live, &probes), StatusCode::SERVICE_UNAVAILABLE);

        probes.session_open.store(false, Ordering::Relaxed);
        assert_eq!(status(&live, &probes), StatusCode::OK);

        // Reopening at the same position must discard the old pending input.
        progress.restart(20);
        probes.session_open.store(true, Ordering::Relaxed);
        assert_eq!(status(&ready, &probes), StatusCode::OK);
        assert_eq!(status(&live, &probes), StatusCode::OK);
    }
}
