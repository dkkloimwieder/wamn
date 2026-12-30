//! Route across an upstream replacement through the production proxy.

use std::sync::atomic::{AtomicUsize, Ordering};

use http_body_util::Empty;
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpStream;
use wamn_kubernetes::web_release::{ReleaseAnnotation, WEB_RELEASE_ANNOTATION};

use super::{IdleConnection, UpstreamConnection, http1};
use crate::*;

fn upstream_request(address: SocketAddr, method: Method) -> hyper::Request<ProxyBody> {
    hyper::Request::builder()
        .uri(format!("http://{address}/"))
        .header(HOST, address.to_string())
        .method(method)
        .body(
            Empty::<Bytes>::new()
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
        .unwrap()
}

async fn receive_headers(listener: &TcpListener, accepted: &mut usize) -> BufReader<TcpStream> {
    let (stream, _) = listener.accept().await.unwrap();
    *accepted += 1;
    let mut stream = BufReader::new(stream);
    read_headers(&mut stream).await;
    stream
}

async fn read_headers(stream: &mut BufReader<impl tokio::io::AsyncRead + Unpin>) {
    let mut line = String::new();
    loop {
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            return;
        }
        line.clear();
    }
}

async fn reply(listener: &TcpListener, accepted: &mut usize) -> BufReader<TcpStream> {
    let mut stream = receive_headers(listener, accepted).await;
    stream
        .get_mut()
        .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
        .await
        .unwrap();
    stream
}

#[tokio::test(start_paused = true)]
async fn host_connect_timeouts_recover_before_sending_the_post() {
    host_post_recovery(ServiceAddress::Unknown, super::CONNECT_RETRIES + 1).await;
}

#[tokio::test(start_paused = true)]
async fn listed_host_recovers_after_extra_timeouts() {
    host_post_recovery(ServiceAddress::Listed, super::CONNECT_RETRIES + 2).await;
}

#[tokio::test(start_paused = true)]
async fn host_without_a_listed_address_can_answer() {
    host_post_recovery(ServiceAddress::Absent, 0).await;
}

async fn tls_post() -> (
    TcpListener,
    Proxy,
    hyper::Request<ProxyBody>,
    rustls::ServerConfig,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let certificate = rcgen::generate_simple_self_signed(vec![address.ip().to_string()]).unwrap();
    let proxy = proxy(certificate.cert.pem().as_bytes(), Duration::from_secs(3)).unwrap();
    let server = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![certificate.cert.into()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
    )
    .unwrap();
    let mut request = upstream_request(address, Method::POST);
    *request.uri_mut() = format!("https://{address}/").parse().unwrap();
    (listener, proxy, request, server)
}

async fn host_post_recovery(state: ServiceAddress, stalls: usize) {
    let (listener, mut proxy, request, server) = tls_post().await;
    if state != ServiceAddress::Unknown {
        proxy.address = Box::new(move |_| state);
    }
    let replacement = async {
        for _ in 0..stalls {
            let (mut socket, _) = listener.accept().await.unwrap();
            tokio::io::copy(&mut socket, &mut tokio::io::sink())
                .await
                .unwrap();
        }
        let (socket, _) = listener.accept().await.unwrap();
        let tls = tokio_rustls::TlsAcceptor::from(Arc::new(server));
        let mut stream = BufReader::new(tls.accept(socket).await.unwrap());
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(line.split_whitespace().next(), Some("POST"));
        read_headers(&mut stream).await;
        stream
            .get_mut()
            .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
            .await
            .unwrap();
        stream
    };
    let (response, _stream) = tokio::time::timeout(PROXY_TIMEOUT, async {
        tokio::join!(proxy.send(request, Destination::Host), replacement)
    })
    .await
    .unwrap();
    assert_eq!(response.unwrap().status(), StatusCode::NO_CONTENT);
}

#[tokio::test(start_paused = true)]
async fn host_without_an_address_stops_after_three_dials() {
    stalled_host(0).await;
}

#[tokio::test(start_paused = true)]
async fn host_timeouts_count_from_address_removal() {
    stalled_host(2).await;
}

async fn stalled_host(listed_dials: usize) {
    let (listener, mut proxy, request, _) = tls_post().await;
    let accepted = Arc::new(AtomicUsize::new(0));
    let dials = Arc::clone(&accepted);
    proxy.address = Box::new(move |host| {
        assert_eq!(host, "127.0.0.1");
        if listed_dials > 0 && dials.load(Ordering::Relaxed) <= listed_dials {
            ServiceAddress::Listed
        } else {
            ServiceAddress::Absent
        }
    });
    let start = tokio::time::Instant::now();
    let send = tokio::time::timeout(PROXY_TIMEOUT, proxy.send(request, Destination::Host));
    tokio::pin!(send);
    let mut sockets = Vec::new();
    loop {
        tokio::select! {
            result = &mut send => {
                assert!(result.unwrap().is_err());
                break;
            }
            socket = listener.accept() => {
                sockets.push(socket.unwrap().0);
                accepted.store(sockets.len(), Ordering::Relaxed);
            }
        }
    }
    assert_eq!(sockets.len(), listed_dials + 3);
    if listed_dials == 0 {
        assert_eq!(start.elapsed().as_secs(), 5);
    }
}

#[tokio::test(start_paused = true)]
async fn refused_connection_recovers_when_the_replacement_starts_listening() {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = socket.local_addr().unwrap();
    let proxy = proxy(
        include_bytes!("fixtures/rollout-ca.pem"),
        Duration::from_secs(3),
    )
    .unwrap();
    let (response, _stream) = tokio::time::timeout(PROXY_TIMEOUT, async {
        tokio::try_join!(
            proxy.send(upstream_request(address, Method::POST), Destination::Host),
            async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let listener = socket.listen(1)?;
                Ok(reply(&listener, &mut 0).await)
            },
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test(start_paused = true)]
async fn server_close_between_requests_recovers() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let proxy = proxy(
            include_bytes!("fixtures/rollout-ca.pem"),
            Duration::from_secs(3),
        )
        .unwrap();
        let mut accepted = 0;

        // Drive the first socket on this task so it cannot write while the peer closes.
        let stream = TcpStream::connect(address)
            .await
            .unwrap()
            .into_std()
            .unwrap();
        let peer_state = TcpStream::from_std(stream.try_clone().unwrap()).unwrap();
        let stream = TcpStream::from_std(stream).unwrap();
        let (mut sender, driver) = http1::handshake(TokioIo::new(stream)).await.unwrap();
        let mut driver = Box::pin(driver);
        tokio::select! {
            result = &mut driver => panic!("first socket closed before becoming ready: {result:?}"),
            result = sender.ready() => result.unwrap(),
        }
        let origin = upstream_request(address, Method::GET).into_parts().0.uri;
        proxy.idle.lock().unwrap().push(IdleConnection {
            origin: (
                origin.scheme().unwrap().clone(),
                origin.authority().unwrap().clone(),
            ),
            connection: UpstreamConnection {
                sender,
                expires_at: tokio::time::Instant::now() + Duration::from_secs(3),
            },
        });
        let (first, server) = tokio::select! {
            result = &mut driver => panic!("first socket closed early: {result:?}"),
            result = async {
                tokio::join!(
                    proxy.send(upstream_request(address, Method::GET), Destination::Host),
                    reply(&listener, &mut accepted),
                )
            } => result,
        };
        assert_eq!(first.unwrap().status(), StatusCode::NO_CONTENT);
        assert!(proxy.idle.lock().unwrap()[0].connection.sender.is_ready());

        let mut second =
            std::pin::pin!(proxy.send(upstream_request(address, Method::GET), Destination::Host));
        std::future::poll_fn(|cx| {
            assert!(second.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        assert!(proxy.idle.lock().unwrap().is_empty());
        drop(server);
        assert_eq!(peer_state.peek(&mut [0]).await.unwrap(), 0);
        // Let the reactor report EOF on the driver's descriptor too.
        tokio::time::sleep(Duration::from_millis(1)).await;

        tokio::join!(
            async { assert_eq!(second.await.unwrap().status(), StatusCode::NO_CONTENT) },
            async {
                driver.as_mut().await.unwrap();
                drop(driver);
                reply(&listener, &mut accepted).await;
            },
        );
        assert_eq!(accepted, 2);
    })
    .await
    .expect("the proxy exchange finishes within the test bound");
}

#[tokio::test(start_paused = true)]
async fn server_close_during_request_returns_an_error_without_replay() {
    async fn receive_post(server: &mut BufReader<TcpStream>) {
        let mut request_line = String::new();
        assert_ne!(server.read_line(&mut request_line).await.unwrap(), 0);
        assert_eq!(request_line.split_whitespace().next(), Some("POST"));
        read_headers(server).await;
        assert_eq!(server.read_u8().await.unwrap(), b'x');
    }

    tokio::time::timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let proxy = proxy(
            include_bytes!("fixtures/rollout-ca.pem"),
            Duration::from_secs(3),
        )
        .unwrap();
        let mut accepted = 0;
        let (first, mut server) = tokio::join!(
            proxy.send(upstream_request(address, Method::GET), Destination::Host),
            reply(&listener, &mut accepted),
        );
        assert_eq!(first.unwrap().status(), StatusCode::NO_CONTENT);

        let post = upstream_request(address, Method::POST).map(|_| {
            Full::new(Bytes::from_static(b"x"))
                .map_err(|never| match never {})
                .boxed_unsync()
        });
        let (acknowledge, acknowledged) = tokio::sync::oneshot::channel();
        let mut post_deliveries = 0;
        let exchange = async {
            receive_post(&mut server).await;
            post_deliveries += 1;
            acknowledge.send(()).unwrap();
            drop(server);
            // If the proxy replays the POST, allow the replay to succeed.
            let (stream, _) = listener.accept().await.unwrap();
            let mut replay = BufReader::new(stream);
            receive_post(&mut replay).await;
            post_deliveries += 1;
            replay
                .get_mut()
                .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .await
                .unwrap();
            std::future::pending::<()>().await;
        };
        let (response, delivery) = tokio::select! {
            result = async { tokio::join!(proxy.send(post, Destination::Host), acknowledged) } => result,
            () = exchange => unreachable!(),
        };
        delivery.expect("the server read the POST body before closing");
        assert!(response.is_err());
        assert_eq!(post_deliveries, 1);
    })
    .await
    .expect("the proxy exchange finishes within the test bound");
}

#[tokio::test(start_paused = true)]
async fn open_upload_uses_a_different_connection_for_the_next_request() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let proxy = proxy(
            include_bytes!("fixtures/rollout-ca.pem"),
            Duration::from_secs(3),
        )
        .unwrap();

        let (finish, remaining) = tokio::sync::oneshot::channel();
        let mut upload = upstream_request(address, Method::POST);
        upload
            .headers_mut()
            .insert(hyper::header::TRANSFER_ENCODING, "chunked".parse().unwrap());
        *upload.body_mut() = Full::new(Bytes::from_static(b"x"))
            .map_err(|never| match never {})
            .with_trailers(async {
                remaining.await.unwrap();
                None
            })
            .boxed_unsync();
        let (incoming, mut body) = tokio::sync::mpsc::channel(1);
        let mut tasks = tokio::task::JoinSet::new();
        let mut accepted = 0;
        let (first, ()) = tokio::join!(proxy.send(upload, Destination::Host), async {
            let (stream, _) = listener.accept().await.unwrap();
            accepted += 1;
            let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                incoming.try_send(request.into_body()).unwrap();
                std::future::ready(Ok::<_, Infallible>(
                    Response::builder()
                        .status(StatusCode::NO_CONTENT)
                        .body(Empty::<Bytes>::new())
                        .unwrap(),
                ))
            });
            tasks.spawn(async move {
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                    .unwrap();
            });
        });
        assert_eq!(first.unwrap().status(), StatusCode::NO_CONTENT);

        let (second, ()) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(
                proxy.send(upstream_request(address, Method::GET), Destination::Host),
                async {
                    let mut stream = receive_headers(&listener, &mut accepted).await;
                    assert!(proxy.idle.lock().unwrap().iter().any(|entry| {
                        !entry.connection.sender.is_ready() && !entry.connection.sender.is_closed()
                    }));
                    stream
                        .get_mut()
                        .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                        .await
                        .unwrap();
                },
            )
        })
        .await
        .expect("the next request finishes while the first upload is still open");
        assert_eq!(second.unwrap().status(), StatusCode::NO_CONTENT);
        assert_eq!(accepted, 2);

        finish.send(()).unwrap();
        let upload = body.recv().await.unwrap().collect().await.unwrap();
        assert_eq!(upload.to_bytes(), Bytes::from_static(b"x"));
        tasks.shutdown().await;
    })
    .await
    .expect("the proxy exchange finishes within the test bound");
}

#[tokio::test(start_paused = true)]
async fn response_trailers_return_the_connection_to_the_pool() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let proxy = proxy(
            include_bytes!("fixtures/rollout-ca.pem"),
            Duration::from_secs(3),
        )
        .unwrap();
        let (response, mut server) = tokio::join!(
            proxy.send(upstream_request(address, Method::GET), Destination::Host),
            async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut server = BufReader::new(stream);
                read_headers(&mut server).await;
                server.get_mut().write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: x-end\r\n\r\n1\r\nx\r\n0\r\nx-end: yes\r\n\r\n",
                ).await.unwrap();
                server
            },
        );
        let mut body = response.unwrap().into_body();
        loop {
            if let Ok(trailers) = body.frame().await.unwrap().unwrap().into_trailers() {
                assert_eq!(trailers["x-end"], "yes");
                break;
            }
        }
        // Hyper's HTTP/1 writer drops the body after it reads the trailer frame.
        drop(body);

        let (response, ()) = tokio::join!(
            proxy.send(upstream_request(address, Method::GET), Destination::Host),
            async {
                tokio::select! {
                    () = read_headers(&mut server) => {}
                    socket = listener.accept() => panic!("proxy opened another socket: {socket:?}"),
                }
                server.get_mut().write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await.unwrap();
            },
        );
        assert_eq!(response.unwrap().status(), StatusCode::NO_CONTENT);
    })
    .await
    .expect("the proxy exchange finishes within the test bound");
}

#[tokio::test(start_paused = true)]
async fn http_10_connect_is_rejected_before_dialing() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let proxy = proxy(
        include_bytes!("fixtures/rollout-ca.pem"),
        Duration::from_secs(3),
    )
    .unwrap();
    let mut request = upstream_request(address, Method::CONNECT);
    *request.version_mut() = hyper::Version::HTTP_10;
    tokio::select! {
        response = proxy.send(request, Destination::Host) => assert!(response.is_err()),
        socket = listener.accept() => panic!("proxy dialed for HTTP/1.0 CONNECT: {socket:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn host_replacement_reuses_then_renews_the_connection() {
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
            client: None,
            release,
        };
        let selected = Arc::new(AtomicUsize::new(0));
        let accepted = Arc::new(AtomicUsize::new(0));
        let current = Arc::clone(&selected);
        let accepted_connections = Arc::clone(&accepted);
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
                        accepted_connections.fetch_add(1, Ordering::SeqCst);
                        let upstream = upstream.to_string();
                        connections.spawn(async move {
                            let service = service_fn(|request: hyper::Request<hyper::body::Incoming>| {
                                assert_eq!(request.method(), Method::POST);
                                assert_eq!(request.headers()[HOST], upstream);
                                assert_eq!(request.uri().path(), "/mutate");
                                std::future::ready(Ok::<_, Infallible>(Response::builder()
                                    .header("x-backend", backend.to_string())
                                    .body(Full::new(Bytes::from_static(b"ok")))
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

        let renewal = Duration::from_secs(3);
        let proxy = proxy(include_bytes!("fixtures/rollout-ca.pem"), renewal).unwrap();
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
                let path = upstream_path(request.uri().path(), route.release.app.as_ref().unwrap()).unwrap();
                proxy_upstream(
                    &route,
                    request,
                    &proxy,
                    host,
                    (peer, 0),
                    path,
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
        let console = hyper::Request::get("/urn:wamn:org:acme/projects?tab=activity")
            .header(HOST, host)
            .body(Full::new(Bytes::new()))
            .unwrap();
        let response = client.send_request(console).await.unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()[LOCATION],
            "https://mgmt.acme.example.test/urn:wamn:org:acme/projects?tab=activity"
        );
        response.into_body().collect().await.unwrap();
        for (selected_backend, expected_backend, age_connection) in
            [(0, "0", false), (1, "0", false), (1, "1", true)]
        {
            selected.store(selected_backend, Ordering::SeqCst);
            if age_connection {
                tokio::time::advance(renewal).await;
            }
            let request = hyper::Request::builder()
                .method(Method::POST)
                .uri("/api/mutate")
                .header(HOST, host)
                .body(Full::new(Bytes::new()))
                .unwrap();
            let response = client.send_request(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()["x-backend"], expected_backend);
            response.into_body().collect().await.unwrap();
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 2);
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
    }}, {"metadata": {
        "name": "c-acme-http", "namespace": "acme",
        "labels": {"wamn.dev/web-release": "true"},
        "annotations": {(WEB_RELEASE_ANNOTATION): json!({
            "digest": wamn_digest::bytes_sha256(b"control")
        }).to_string()}
    }}]})
    .to_string();
    let namespaces = json!({"metadata": {"resourceVersion": "1"}, "items": [{"metadata": {
        "name": "acme--dev", "labels": {
            "wamn.dev/env": "true", "wamn.dev/org-workloads": "true", "wamn.dev/org-name": "acme"
        }
    }}, {"metadata": {
        "name": "acme", "labels": {"wamn.dev/org": "true", "wamn.dev/org-name": "acme"}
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
                    ("/apis/discovery.k8s.io/v1/endpointslices", false) => {
                        r#"{"metadata":{"resourceVersion":"3"},"items":[]}"#
                    }
                    (
                        "/api/v1/namespaces"
                        | "/api/v1/services"
                        | "/apis/discovery.k8s.io/v1/endpointslices",
                        true,
                    ) => "",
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
