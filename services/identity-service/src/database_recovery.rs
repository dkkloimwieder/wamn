//! Database recovery when established TCP connections stop carrying replies.

use super::*;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::timeout;
use wamn_test_infrastructure::database::{PASSWORD, system};

async fn relay(url: &mut url::Url) -> watch::Sender<bool> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = url.socket_addrs(|| None).unwrap()[0];
    url.set_port(Some(listener.local_addr().unwrap().port()))
        .unwrap();
    let (online, state) = watch::channel(true);
    tokio::spawn(async move {
        loop {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut state = state.clone();
            let forward = *state.borrow_and_update();
            tokio::spawn(async move {
                if forward {
                    let mut server = TcpStream::connect(upstream).await.unwrap();
                    tokio::select! {
                        biased;
                        _ = state.changed() => {}
                        _ = tokio::io::copy_bidirectional(&mut client, &mut server) => return,
                    }
                }
                // Only new connections recover. Keep this socket open until teardown.
                while state.changed().await.is_ok() {}
                drop(client);
            });
        }
    });
    online
}

async fn get(service: &IdentityService, path: &str) -> StatusCode {
    let (client, server) = tokio::io::duplex(8192);
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(client))
        .await
        .unwrap();
    tokio::spawn(connection);
    let handler = service_fn(|request| {
        service.respond(
            request,
            std::net::Ipv4Addr::LOCALHOST.into(),
            Listener::General,
        )
    });
    let server = http1::Builder::new()
        .keep_alive(false)
        .serve_connection(TokioIo::new(server), handler);
    let request = Request::get(path).body(Full::new(Bytes::new())).unwrap();
    let (served, reply) = tokio::join!(server, sender.send_request(request));
    served.unwrap();
    reply.unwrap().status()
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn readiness_and_jwks_reconnect_after_lost_replies() {
    let system = system().await.unwrap();
    let login = system.declared_login("wamn_identity_issuer").unwrap();
    let mut url = system.login_url(login, PASSWORD).unwrap();
    let online = relay(&mut url).await;
    let config = IdentityConfig::new(&system.identity_issuer, url.as_str())
        .await
        .unwrap();
    let mut key = zeroize::Zeroizing::new([0; 32]);
    rustls::crypto::aws_lc_rs::default_provider()
        .secure_random
        .fill(key.as_mut())
        .unwrap();
    let service = IdentityService::connect(config, wamn_key::from_secret(key.as_ref()).unwrap())
        .await
        .unwrap();

    for (first, second) in [("/readyz", JWKS_PATH), (JWKS_PATH, "/readyz")] {
        online.send(false).unwrap();
        let (a, b) = timeout(IO_TIMEOUT + Duration::from_secs(1), async {
            tokio::join!(biased; get(&service, first), get(&service, second))
        })
        .await
        .unwrap();
        assert_eq!(a, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(b, StatusCode::SERVICE_UNAVAILABLE);
        online.send(true).unwrap();
        assert_eq!(get(&service, first).await, StatusCode::OK);
        assert_eq!(get(&service, second).await, StatusCode::OK);
    }
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn cancelled_query_and_stalled_return_release_the_only_pool_permit() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let mut url = url::Url::parse(postgres.admin_url()).unwrap();
    let online = relay(&mut url).await;
    let pool = wamn_postgres::pool(url.as_str(), 1).await.unwrap();
    let mut connection = RequestConnection::acquire(&pool).await.unwrap();
    online.send(false).unwrap();
    assert!(
        timeout(Duration::from_millis(100), async move {
            sqlx::query("SELECT 1")
                .execute(connection.as_mut())
                .await
                .unwrap();
        })
        .await
        .is_err()
    );

    online.send(true).unwrap();
    let mut connection = RequestConnection::acquire(&pool).await.unwrap();
    connection.as_mut().ping().await.unwrap();
    online.send(false).unwrap();
    connection.release();
    online.send(true).unwrap();
    timeout(IO_TIMEOUT * 2, async {
        while pool.size() != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let mut replacement = RequestConnection::acquire(&pool).await.unwrap();
    replacement.as_mut().ping().await.unwrap();
}
