use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Request, Response, body::Incoming, service::service_fn};
use hyper_util::rt::TokioIo;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::NamedTempFile;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio_rustls::TlsAcceptor;
/// A certificate authority and a server certificate for 127.0.0.1.
pub fn certificates() -> (rcgen::Certificate, rcgen::Certificate, KeyPair) {
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("CA parameters");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca_key = KeyPair::generate().expect("CA key");
    let ca = ca_params.self_signed(&ca_key).expect("CA certificate");
    let issuer = Issuer::new(ca_params, ca_key);
    let server_key = KeyPair::generate().expect("server key");
    let server = CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .expect("server parameters")
        .signed_by(&server_key, &issuer)
        .expect("server certificate");
    (ca, server, server_key)
}

fn tls(directory: &Path) -> (PathBuf, TlsAcceptor) {
    let (ca, server, server_key) = certificates();
    let ca_file = directory.join("platform-ca.pem");
    std::fs::write(&ca_file, ca.pem()).expect("write the CA file");
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("TLS versions")
    .with_no_client_auth()
    .with_single_cert(
        vec![server.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(server_key.serialize_der()).into(),
    )
    .expect("server TLS");
    (ca_file, TlsAcceptor::from(Arc::new(config)))
}

pub struct Call {
    pub path: String,
    pub authorized: bool,
    pub body: Value,
    reply: oneshot::Sender<(u16, Value)>,
}

impl Call {
    pub fn answer(self, status: u16, body: Value) {
        self.reply.send((status, body)).unwrap();
    }
    pub fn accept(self) {
        let id = &self.body[0]["request_id"];
        let answer = json!([{"request_id":id,"value":{}}]);
        self.answer(200, answer);
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    #[serde(rename = "request_id")]
    _request_id: String,
    #[serde(rename = "idempotency_key")]
    _idempotency_key: String,
    #[serde(rename = "label")]
    _label: String,
}

pub struct Platform {
    invalid_create: Arc<AtomicBool>,
    pub config: String,
    listener: Option<TcpListener>,
    tls: TlsAcceptor,
    tx: mpsc::Sender<Call>,
    rx: mpsc::Receiver<Call>,
}

impl Drop for Platform {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(
                !self.invalid_create.load(Ordering::Relaxed),
                "invalid counter create"
            );
        }
    }
}

impl Platform {
    pub async fn new(directory: &Path) -> (Self, NamedTempFile) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (ca, tls) = tls(directory);
        let mut token = NamedTempFile::new().unwrap();
        token.write_all(b"device-test").unwrap();
        let common = format!(
            r#"type="http"
url="https://{addr}/plant/app/api"
token_file="{}"
ca_file="{}"
"#,
            token.path().display(),
            ca.display()
        );
        let config = format!(
            r"
[connection.platform]
{common}
[connection.readings]
{common}
store_and_forward=true
max_attempts=2
retry_wait_seconds=1
max_reconnect_wait_seconds=1
max_retry_wait_seconds=1
timeout_seconds=5
"
        );
        let (tx, rx) = mpsc::channel(10);
        (
            Self {
                invalid_create: Arc::default(),
                config,
                listener: Some(listener),
                tls,
                tx,
                rx,
            },
            token,
        )
    }

    pub fn start(&mut self) -> tokio::task::JoinHandle<()> {
        let listener = self.listener.take().unwrap();
        let invalid_create = Arc::clone(&self.invalid_create);
        let tx = self.tx.clone();
        let tls = self.tls.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let tls = tls.clone();
                let invalid_create = Arc::clone(&invalid_create);
                let tx = tx.clone();
                tokio::spawn(async move {
                    let Ok(stream) = tls.accept(tcp).await else {
                        return;
                    };
                    let service = service_fn(move |request: Request<Incoming>| {
                        let invalid_create = Arc::clone(&invalid_create);
                        let tx = tx.clone();
                        async move {
                            let path = request.uri().to_string();
                            let authorized = request
                                .headers()
                                .get("authorization")
                                .is_some_and(|value| value == "Bearer device-test");
                            let create = request.method() == hyper::Method::POST
                                && request.uri().path().ends_with("/counter/create");
                            let bytes = request.into_body().collect().await.unwrap().to_bytes();
                            if create
                                && !serde_json::from_slice::<Vec<Create>>(&bytes)
                                    .is_ok_and(|items| !items.is_empty())
                            {
                                invalid_create.store(true, Ordering::Relaxed);
                                return Ok(Response::builder()
                                    .status(400)
                                    .header("connection", "close")
                                    .body(Full::new(Bytes::from_static(
                                        br#"{"error":{"code":"invalid_input"}}"#,
                                    )))
                                    .unwrap());
                            }
                            let body = if bytes.is_empty() {
                                Value::Null
                            } else {
                                serde_json::from_slice(&bytes).unwrap()
                            };
                            let (reply, rx) = oneshot::channel();
                            tx.send(Call {
                                path,
                                authorized,
                                body,
                                reply,
                            })
                            .await
                            .unwrap();
                            let (status, body) = rx.await?;
                            Ok::<_, oneshot::error::RecvError>(
                                Response::builder()
                                    .status(status)
                                    .header("connection", "close")
                                    .body(Full::new(Bytes::from(body.to_string())))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        })
    }
    pub async fn next(&mut self) -> Call {
        tokio::time::timeout(std::time::Duration::from_secs(30), self.rx.recv())
            .await
            .unwrap()
            .unwrap()
    }
}
