//! Live tests for contention, release, and loss of environment locks.

use sqlx::Row as _;
use std::time::Duration;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};
use wamn_registry::Triple;

use crate::env::database::DatabaseConnection;
use crate::registry::lifecycle_lock::LifecycleLock;

#[tokio::test]
#[ignore = "requires: docker"]
async fn a_second_verb_refuses_until_the_holder_is_gone() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = postgres.create_database("project").await.unwrap();
    let url = database.as_str();
    let prod = Triple::new(
        "acme".parse().unwrap(),
        "prod".parse().unwrap(),
        "wms".parse().unwrap(),
    );

    let held = LifecycleLock::open(DatabaseConnection::Direct(url), &prod.org, &prod.env)
        .await
        .unwrap();
    let waiting = LifecycleLock::wait_for_env(
        wamn_postgres::connect(url).await.unwrap(),
        &prod.org,
        &prod.env,
    );
    tokio::pin!(waiting);
    tokio::select! {
        result = &mut waiting => panic!("wait ended before release: {result:?}"),
        result = timeout(
            Duration::from_secs(7),
            LifecycleLock::open(DatabaseConnection::Direct(url), &prod.org, &prod.env),
        ) => assert!(result.unwrap().is_err()),
    }
    let dev = "dev".parse().unwrap();
    let other = LifecycleLock::open(DatabaseConnection::Direct(url), &prod.org, &dev)
        .await
        .unwrap();
    other.release().await;

    held.release().await;
    timeout(Duration::from_secs(7), waiting)
        .await
        .unwrap()
        .unwrap()
        .release()
        .await;
    LifecycleLock::open(DatabaseConnection::Direct(url), &prod.org, &prod.env)
        .await
        .unwrap()
        .release()
        .await;
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn abandoned_sessions_expire_even_when_a_proxy_keeps_the_socket_open() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = postgres.create_database("project").await.unwrap();
    let triple = Triple::new(
        "acme".parse().unwrap(),
        "prod".parse().unwrap(),
        "wms".parse().unwrap(),
    );
    let mut tasks = JoinSet::new();
    let mut observer = wamn_postgres::connect(database.as_str()).await.unwrap();
    tasks.spawn(async move {});

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut proxy_url = url::Url::parse(database.as_str()).unwrap();
    let server_port = proxy_url.port().unwrap();
    proxy_url
        .set_port(Some(listener.local_addr().unwrap().port()))
        .unwrap();
    let (stopped, client_stopped) = tokio::sync::oneshot::channel();
    tasks.spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut server = TcpStream::connect(("127.0.0.1", server_port))
            .await
            .unwrap();
        let (mut client_read, mut client_write) = client.split();
        let (mut server_read, mut server_write) = server.split();
        // copy does not forward EOF as a shutdown to the server socket.
        tokio::select! {
            _ = tokio::io::copy(&mut client_read, &mut server_write) => {},
            _ = tokio::io::copy(&mut server_read, &mut client_write) => {},
        }
        stopped.send(()).unwrap();
        std::future::pending::<()>().await;
        drop(server);
    });
    let held = LifecycleLock::open(
        DatabaseConnection::Direct(proxy_url.as_str()),
        &triple.org,
        &triple.env,
    )
    .await
    .unwrap();
    let pid: i32 = sqlx::query("SELECT pg_backend_pid()")
        .fetch_one(&mut *held.client().await)
        .await
        .unwrap()
        .get(0);
    drop(held);
    timeout(Duration::from_secs(1), client_stopped)
        .await
        .unwrap()
        .unwrap();
    assert!(sqlx::query("SELECT EXISTS (SELECT FROM pg_locks WHERE pid = $1 AND locktype = 'advisory' AND granted)").bind(pid).fetch_one(&mut observer).await.unwrap().get::<bool, _>(0), "the abandoned server session still holds its lock");

    let recovered = timeout(
        Duration::from_secs(7),
        LifecycleLock::open(
            DatabaseConnection::Direct(database.as_str()),
            &triple.org,
            &triple.env,
        ),
    )
    .await
    .expect("an abandoned lock becomes available within the acquisition bound")
    .unwrap();
    recovered.release().await;
    assert!(
        !sqlx::query("SELECT EXISTS (SELECT FROM pg_stat_activity WHERE pid = $1)")
            .bind(pid)
            .fetch_one(&mut observer)
            .await
            .unwrap()
            .get::<bool, _>(0),
        "PostgreSQL ends the abandoned session"
    );
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn lock_loss_cancels_the_protected_operation() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let database = postgres.create_database("project").await?;
    let triple = Triple::new(
        "acme".parse().unwrap(),
        "prod".parse().unwrap(),
        "wms".parse().unwrap(),
    );
    let mut observer = wamn_postgres::connect(database.as_str()).await?;
    let lock = LifecycleLock::open(
        DatabaseConnection::Direct(database.as_str()),
        &triple.org,
        &triple.env,
    )
    .await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *lock.client().await)
        .await?;
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .execute(&mut observer)
        .await?;
    let result = timeout(
        Duration::from_secs(5),
        lock.protect(std::future::pending::<anyhow::Result<()>>()),
    )
    .await?;
    assert!(result.is_err());
    lock.release().await;
    LifecycleLock::open(
        DatabaseConnection::Direct(database.as_str()),
        &triple.org,
        &triple.env,
    )
    .await?
    .release()
    .await;
    Ok(())
}
