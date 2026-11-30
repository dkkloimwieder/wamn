//! Local HTTPS identity fixture for control requests.

use std::sync::Arc;

use anyhow::{Context as _, ensure};
use http_body_util::BodyExt as _;
use hyper::{Method, Request, Response, StatusCode, body::Incoming, header};
use hyper_util::rt::TokioIo;
use rustls::pki_types::PrivatePkcs8KeyDer;
use tokio::{net::TcpListener, sync::oneshot, task::JoinSet};
use tokio_rustls::TlsAcceptor;
use wamn_identity_client::users::UserClient;
use wamn_identity_protocol::{
    nats::{REFRESH_ACCOUNT_PATH, RefreshAccount},
    wire::{PrincipalRequest, UserRequest, UserResponse},
};

use crate::body::{HttpBody, empty_response, json_response};

const TOKEN: &str = "fixture-control";

pub(super) struct Fixture {
    stop: oneshot::Sender<()>,
    server: JoinSet<anyhow::Result<()>>,
    _files: tempfile::TempDir,
}

impl Fixture {
    pub(super) async fn finish(mut self) -> anyhow::Result<()> {
        let _ = self.stop.send(());
        self.server
            .join_next()
            .await
            .context("identity fixture task is missing")??
    }
}

pub(super) async fn start() -> anyhow::Result<(UserClient, Fixture)> {
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()])?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.cert.der().clone()],
            PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
        )?;
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("https://{}", listener.local_addr()?);
    let files = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let ca = files.path().join("ca.pem");
    let token = files.path().join("token");
    std::fs::write(&ca, certificate.cert.pem())?;
    std::fs::write(&token, TOKEN)?;
    let client = UserClient::new(&endpoint, &ca, &token)?;

    let mut server = JoinSet::new();
    let (stop, mut stopped) = oneshot::channel();
    server.spawn(async move {
        loop {
            let (stream, _) = tokio::select! {
                accepted = listener.accept() => accepted?,
                _ = &mut stopped => return Ok(()),
            };
            let stream = acceptor.accept(stream).await?;
            hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), hyper::service::service_fn(respond))
                .await?;
        }
    });
    Ok((
        client,
        Fixture {
            stop,
            server,
            _files: files,
        },
    ))
}

async fn respond(request: Request<Incoming>) -> anyhow::Result<Response<HttpBody>> {
    let (parts, body) = request.into_parts();
    ensure!(
        parts.method == Method::POST,
        "expected an identity POST request"
    );
    let token = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    ensure!(token == Some(TOKEN), "expected the fixture bearer token");

    let body = body.collect().await?.to_bytes();
    match parts.uri.path() {
        "/users" => {
            serde_json::from_slice::<UserRequest>(&body)?;
            let response = UserResponse {
                principal_id: "00000000-0000-0000-0000-000000000001".parse()?,
                enrolled: false,
            };
            Ok(json_response(200, &serde_json::to_value(response)?))
        }
        "/invitations" => {
            serde_json::from_slice::<PrincipalRequest>(&body)?;
            Ok(empty_response(StatusCode::CREATED))
        }
        "/users/disable" => {
            serde_json::from_slice::<PrincipalRequest>(&body)?;
            Ok(empty_response(StatusCode::NO_CONTENT))
        }
        REFRESH_ACCOUNT_PATH => {
            serde_json::from_slice::<RefreshAccount>(&body)?;
            Ok(empty_response(StatusCode::NO_CONTENT))
        }
        _ => anyhow::bail!("unexpected identity fixture path"),
    }
}
