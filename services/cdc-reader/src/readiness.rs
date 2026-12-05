//! Serve the reader's replication session status to Kubernetes.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use http_body_util::Empty;
use hyper::body::Bytes;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

pub(super) struct SessionReadiness<'a>(&'a AtomicBool);

impl<'a> SessionReadiness<'a> {
    pub(super) fn open(session_open: &'a AtomicBool) -> Self {
        session_open.store(true, Ordering::Relaxed);
        Self(session_open)
    }
}

impl Drop for SessionReadiness<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// Serve `GET /readyz` while the listener is active.
pub async fn serve(listener: TcpListener, session_open: Arc<AtomicBool>) -> ! {
    loop {
        let (socket, _) = match listener.accept().await {
            Ok(connection) => connection,
            Err(error) => {
                tracing::warn!(%error, "could not accept CDC readiness connection");
                tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                continue;
            }
        };
        let session_open = Arc::clone(&session_open);
        tokio::spawn(async move {
            let service = service_fn(|request| {
                let status = status(&request, &session_open);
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

fn status<B>(request: &Request<B>, session_open: &AtomicBool) -> StatusCode {
    match (request.method(), request.uri().path()) {
        (&Method::GET, "/readyz") if session_open.load(Ordering::Relaxed) => StatusCode::OK,
        (&Method::GET, "/readyz") => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::NOT_FOUND,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_follows_the_session() {
        let request = Request::get("/readyz").body(()).unwrap();
        let session_open = AtomicBool::new(false);
        assert_eq!(
            status(&request, &session_open),
            StatusCode::SERVICE_UNAVAILABLE
        );
        {
            let _readiness = SessionReadiness::open(&session_open);
            assert_eq!(status(&request, &session_open), StatusCode::OK);
        }
        assert_eq!(
            status(&request, &session_open),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}
