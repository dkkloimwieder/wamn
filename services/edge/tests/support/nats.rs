//! A private NATS process with a WSS device and a standard platform caller.
use super::{login, platform};
use serde_json::Value;
use std::{
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::time::{sleep, timeout};
use wamn_identity::nats::{Permissions, SubjectPermission, User, credentials};
use wamn_routes::edge_call as wire;

pub struct Broker {
    private: tempfile::TempDir,
    child: Child,
    pub config: String,
    pub client: async_nats::Client,
    monitor: u16,
}
impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn start(path: &std::path::Path) -> Child {
    Command::new(
        std::env::var_os("WAMN_NATIVE_C_NATS_BIN").expect("requires WAMN_NATIVE_C_NATS_BIN"),
    )
    .arg("-c")
    .arg(path.join("server.conf"))
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .unwrap()
}
impl Broker {
    pub async fn new() -> Self {
        let private = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let dir = private.path();
        let mut creds = tempfile::NamedTempFile::new_in(dir).unwrap();
        let bootstrap = login::operator(creds.as_file_mut()).unwrap();
        let creds = creds.into_temp_path().keep().unwrap();
        let (ca, server, key) = platform::certificates();
        std::fs::write(dir.join("ca.pem"), ca.pem()).unwrap();
        std::fs::write(dir.join("server.crt"), server.pem()).unwrap();
        std::fs::write(dir.join("server.key"), key.serialize_pem()).unwrap();
        let reserve = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let listeners = [reserve(), reserve(), reserve()];
        let [port, ws, monitor] = listeners.each_ref().map(|l| l.local_addr().unwrap().port());
        let root = dir.display();
        let mut config = std::fs::File::create(dir.join("server.conf")).unwrap();
        writeln!(
            config,
            r#"{}
 resolver: MEMORY
 host: 127.0.0.1
 port: {port}
 http: "127.0.0.1:{monitor}"
 websocket {{
 host: 127.0.0.1
 port: {ws}
 tls {{ cert_file: "{root}/server.crt", key_file: "{root}/server.key" }}
 }}"#,
            bootstrap.operator_include
        )
        .unwrap();
        let pair = nkeys::KeyPair::new_user();
        let allow = |subject: &str| SubjectPermission {
            allow: vec![subject.into()],
            deny: vec![],
        };
        let jwt = bootstrap
            .authority
            .platform_user(&User {
                public_key: &pair.public_key(),
                name: "caller",
                permissions: &Permissions {
                    pub_: allow(login::SUBJECT),
                    sub: allow("_INBOX.>"),
                    resp: None,
                },
                expires_at: None,
            })
            .unwrap();
        let options =
            async_nats::ConnectOptions::with_credentials(&credentials(&jwt, &pair).unwrap())
                .unwrap()
                .request_timeout(Some(Duration::from_secs(60)))
                .retry_on_initial_connect();
        let config = format!(
            r#"
 [platform]
 url="wss://127.0.0.1:{ws}"
 creds_file="{}"
 ca_file="{root}/ca.pem"
 role="admin"
 max_reconnect_wait_seconds=1
 "#,
            creds.display()
        );
        drop(listeners);
        let child = start(dir);
        let client = options
            .connect(format!("nats://127.0.0.1:{port}"))
            .await
            .unwrap();
        Self {
            private,
            child,
            config,
            client,
            monitor,
        }
    }

    pub fn restart(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.child = start(self.private.path());
    }
    pub async fn ready(&mut self, count: usize) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        timeout(Duration::from_secs(90), async {
            loop {
                assert!(self.child.try_wait().unwrap().is_none(), "NATS exited");
                if let Ok(mut tcp) =
                    tokio::net::TcpStream::connect(("127.0.0.1", self.monitor)).await
                {
                    tcp.write_all(b"GET /subsz?subs=1 HTTP/1.0\r\nHost: localhost\r\n\r\n")
                        .await
                        .unwrap();
                    let mut response = String::new();
                    tcp.read_to_string(&mut response).await.unwrap();
                    let body: Value =
                        serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
                    if body["subscriptions_list"].as_array().is_some_and(|list| {
                        list.iter()
                            .filter(|s| s["subject"] == login::SUBJECT)
                            .count()
                            == count
                    }) && self.client.connection_state()
                        == async_nats::connection::State::Connected
                    {
                        return;
                    }
                }
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("device subscriptions");
    }
}

pub fn headers(path: &str, remaining_ms: u64) -> async_nats::HeaderMap {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(wire::METHOD, "POST");
    headers.insert(wire::PATH, format!("/{path}"));
    headers.insert(wire::USER, "0b5c7f3e-9a41-4d2e-8f6a-1c2d3e4f5a6b");
    headers.insert(wire::REMAINING_MS, remaining_ms.to_string());
    headers.insert(wamn_event::DEPTH_HEADER, "0");
    headers
}

pub async fn request(client: &async_nats::Client, path: &str, body: Value, status: u16) -> Value {
    let headers = headers(path, 30_000);
    let reply = client
        .request_with_headers(login::SUBJECT, headers, body.to_string().into())
        .await
        .unwrap();
    let headers = reply.headers.unwrap();
    assert_eq!(
        headers.get(wire::STATUS).unwrap().as_str(),
        status.to_string()
    );
    serde_json::from_slice(&reply.payload).unwrap()
}
