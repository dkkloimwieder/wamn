//! Route across an upstream replacement through the production proxy.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use wamn_kubernetes::web_release::{ReleaseAnnotation, WEB_RELEASE_ANNOTATION};

use super::*;

#[tokio::test]
async fn host_replacement_routes_the_next_post_to_the_serving_host() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let host = "dev.acme.example.test";
        let mount = "/shop/stock/";
        let identity_password_url = "https://identity.example";
        let peer = std::net::Ipv4Addr::LOCALHOST.into();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = listener.local_addr().unwrap();
        let mut tasks = tokio::task::JoinSet::new();
        let annotation = json!({
            "project": "shop", "app": "stock", "digest": wamn_digest::bytes_sha256(b"release")
        })
        .to_string();
        let release: Arc<ReleaseAnnotation> = Arc::new(serde_json::from_str(&annotation).unwrap());
        let route = LiveRelease {
            upstream_host: upstream.to_string(),
            org: "acme".parse().unwrap(),
            mount: release.app_mount(),
            release,
        };
        let selected = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let current = Arc::clone(&selected);
        let recorded = Arc::clone(&calls);
        tasks.spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    Some(result) = connections.join_next(), if !connections.is_empty() => {
                        result.unwrap();
                    }
                    accepted = listener.accept() => {
                        let (stream, _) = accepted.unwrap();
                        // A Service selects an endpoint when a connection opens.
                        let backend = current.load(Ordering::SeqCst);
                        let recorded = Arc::clone(&recorded);
                        let upstream = upstream.to_string();
                        connections.spawn(async move {
                            let service = service_fn(|request: hyper::Request<hyper::body::Incoming>| {
                                assert_eq!(request.method(), Method::POST);
                                assert_eq!(request.headers()[HOST], upstream);
                                assert_eq!(request.uri().path(), "/mutate");
                                recorded[backend].fetch_add(1, Ordering::SeqCst);
                                std::future::ready(Ok::<_, Infallible>(Response::builder()
                                    .header("x-backend", backend.to_string())
                                    .body(Full::new(Bytes::new()))
                                    .unwrap()))
                            });
                            hyper::server::conn::http1::Builder::new()
                                .serve_connection(TokioIo::new(stream), service)
                                .await
                                .unwrap();
                        });
                    }
                }
            }
        });

        let proxy = proxy(include_bytes!("fixtures/rollout-ca.pem")).unwrap();
        let web = Web { store: None };
        let releases = watch_fixture(&annotation, &mut tasks).await;
        while matches!(releases.route(host, mount).await, RouteLookup::Loading) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (front, back) = tokio::io::duplex(4096);
        tasks.spawn(async move {
            let service = service_fn(|request: hyper::Request<hyper::body::Incoming>| async {
                if request.method() == Method::GET {
                    return respond(&web, &releases, &proxy, identity_password_url, peer, 0, request)
                        .await;
                }
                let path = upstream_path(request.uri().path(), route.release.app.as_ref()).unwrap();
                proxy_upstream(
                    &route,
                    request,
                    &proxy,
                    host,
                    (peer, 0),
                    (path, true),
                    identity_password_url,
                )
                .await
            });
            hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(back), service)
                .await
                .unwrap();
        });
        let (mut client, connection) = hyper::client::conn::http1::handshake(TokioIo::new(front))
            .await
            .unwrap();
        tasks.spawn(async move { connection.await.unwrap() });
        let redirect = hyper::Request::builder()
            .uri(format!("{}?tab=activity", mount.trim_end_matches('/')))
            .header(HOST, host)
            .body(Full::new(Bytes::new()))
            .unwrap();
        let response = client.send_request(redirect).await.unwrap();
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(response.headers()[LOCATION], format!("{mount}?tab=activity"));
        response.into_body().collect().await.unwrap();
        for backend in 0..calls.len() {
            selected.store(backend, Ordering::SeqCst);
            let request = hyper::Request::builder()
                .method(Method::POST)
                .uri("/api/mutate")
                .header(HOST, host)
                .body(Full::new(Bytes::new()))
                .unwrap();
            let response = client.send_request(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()["x-backend"], backend.to_string());
            response.into_body().collect().await.unwrap();
        }
        for count in calls.iter() {
            assert_eq!(count.load(Ordering::SeqCst), 1, "each POST executes once");
        }
        tasks.shutdown().await;
    })
    .await
    .expect("host replacement finishes within the test bound");
}

async fn watch_fixture(annotation: &str, tasks: &mut tokio::task::JoinSet<()>) -> Arc<Releases> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let services = json!({"metadata": {"resourceVersion": "2"}, "items": [{"metadata": {
        "name": "app-http", "namespace": "acme--dev",
        "labels": {"wamn.dev/web-release": "true"},
        "annotations": {(WEB_RELEASE_ANNOTATION): annotation}
    }}]})
    .to_string();
    let namespaces = json!({"metadata": {"resourceVersion": "1"}, "items": [{"metadata": {
        "name": "acme--dev", "labels": {
            "wamn.dev/env": "true", "wamn.dev/org-workloads": "true", "wamn.dev/org-name": "acme"
        }
    }}]})
    .to_string();
    tasks.spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let service = service_fn(|request: hyper::Request<hyper::body::Incoming>| {
                let watching = request
                    .uri()
                    .query()
                    .is_some_and(|query| query.contains("watch=true"));
                let body: &str = match (request.uri().path(), watching) {
                    ("/api/v1/namespaces", false) => &namespaces,
                    ("/api/v1/services", false) => &services,
                    ("/api/v1/namespaces" | "/api/v1/services", true) => "",
                    (path, _) => panic!("unexpected Kubernetes request {path}"),
                };
                std::future::ready(Ok::<_, Infallible>(
                    Response::builder()
                        .header(hyper::header::CONNECTION, "close")
                        .body(Full::new(Bytes::copy_from_slice(body.as_bytes())))
                        .unwrap(),
                ))
            });
            hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
                .unwrap();
        }
    });
    let releases = Arc::new(Releases::new(
        KubernetesApi::from_config(kube::Config::new(endpoint.parse().unwrap())).unwrap(),
        "example.test".parse().unwrap(),
    ));
    let watching = Arc::clone(&releases);
    tasks.spawn(async move { watching.watch().await });
    releases
}
