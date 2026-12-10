use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use http_body_util::Full;
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper::{Method, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpListener;
use wamn_http_client::{HttpClient, Protocols};

#[tokio::test]
async fn an_http2_client_opens_one_connection_above_the_stream_limit() {
    const CLIENTS: usize = 3;
    const REQUESTS: usize = 6;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let accepted = Arc::new(AtomicUsize::new(0));
    let server = tokio::spawn({
        let accepted = Arc::clone(&accepted);
        async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                accepted.fetch_add(1, Relaxed);
                let service = service_fn(|_| async {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::new())))
                });
                tokio::spawn(
                    hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .max_concurrent_streams(2)
                        .serve_connection(TokioIo::new(stream), service),
                );
            }
        }
    });

    let clients: Vec<_> = (0..CLIENTS)
        .map(|_| {
            HttpClient::platform_builder()
                .protocols(Protocols::Http2)
                .build()
                .unwrap()
        })
        .collect();
    let mut requests = tokio::task::JoinSet::new();
    for client in &clients {
        // The first reply brings the server's stream limit. A new connection refuses streams above it.
        let request = client.request(Method::GET, &url);
        request.send().await.unwrap().bytes(1024).await.unwrap();
        for _ in 0..REQUESTS {
            let request = client.request(Method::GET, &url);
            requests.spawn(async move { request.send().await.unwrap().bytes(1024).await.unwrap() });
        }
    }
    while let Some(result) = requests.join_next().await {
        result.unwrap();
    }
    assert_eq!(accepted.load(Relaxed), CLIENTS);
    server.abort();
}
