//! Observe S3 prefixes and object paths without retaining request headers.

use std::net::{SocketAddr, UdpSocket};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Result, ensure};
use futures_util::stream;
use http_body_util::{BodyExt as _, StreamBody};
use hyper::{
    Request, body::Incoming, client::conn::http1::handshake, server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use object_store::{
    aws::{AwsAuthorizer, AwsCredential},
    client::HttpRequestBody,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
};
use url::Url;

#[derive(Debug, PartialEq, Eq)]
pub enum Call {
    List {
        prefix: String,
        start_after: Option<String>,
        continued: bool,
    },
    Get(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    List,
    Download,
    FirstFrame,
}

pub struct Proxy {
    pub endpoint: Url,
    pub calls: mpsc::UnboundedReceiver<Call>,
    pub paused: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
}

impl Proxy {
    pub async fn start(
        store: &Url,
        hold: Option<Stage>,
        small_pages: Option<(AwsCredential, String)>,
    ) -> Result<Self> {
        // Control refuses loopback. Select a local interface without sending a packet.
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.connect("172.17.0.1:80")?;
        let ip = socket.local_addr()?.ip();
        let listener = TcpListener::bind((ip, 0)).await?;
        let endpoint = Url::parse(&format!("http://{}", listener.local_addr()?))?;
        let target: SocketAddr = store.socket_addrs(|| None)?[0];
        ensure!(target.ip().is_loopback());
        let (record, calls) = mpsc::unbounded_channel();
        let (pause, paused) = mpsc::unbounded_channel();
        let small_pages = small_pages.map(Arc::new);
        tokio::spawn(async move {
            let already_paused = Arc::new(AtomicBool::new(false));
            while let Ok((socket, _)) = listener.accept().await {
                let small_pages = small_pages.as_ref().map(Arc::clone);
                let record = record.clone();
                let pause = pause.clone();
                let already_paused = Arc::clone(&already_paused);
                tokio::spawn(async move {
                    let service = service_fn(|mut request: Request<Incoming>| async {
                        let uri = request.uri();
                        let mut params =
                            url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes());
                        let prefix = params.clone().find(|(key, _)| key == "prefix");
                        let stage = if prefix.is_some() {
                            Stage::List
                        } else {
                            Stage::Download
                        };
                        let call = match prefix {
                            Some((_, prefix)) => Call::List {
                                prefix: prefix.into_owned(),
                                continued: params
                                    .clone()
                                    .any(|(key, _)| key == "continuation-token"),
                                start_after: params
                                    .find(|(key, _)| key == "start-after")
                                    .map(|(_, value)| value.into_owned()),
                            },
                            None => Call::Get(
                                object_store::path::Path::from_url_path(uri.path())?.to_string(),
                            ),
                        };
                        if stage == Stage::List
                            && let Some((credential, region)) = small_pages.as_deref()
                        {
                            // The S3 signature covers the query, including max-keys.
                            let mut url = Url::parse(&format!("http://{target}{uri}"))?;
                            url.query_pairs_mut().append_pair("max-keys", "2");
                            let mut signed =
                                Request::get(url.as_str()).body(HttpRequestBody::empty())?;
                            AwsAuthorizer::new(credential, "s3", region)
                                .try_authorize(&mut signed, None)?;
                            *request.uri_mut() = url[url::Position::BeforePath..].parse()?;
                            request
                                .headers_mut()
                                .insert(hyper::header::HOST, target.to_string().parse()?);
                            request.headers_mut().extend(signed.into_parts().0.headers);
                        }
                        record.send(call)?;
                        if hold == Some(stage) && !already_paused.swap(true, Ordering::Relaxed) {
                            let (release, wait) = oneshot::channel();
                            pause.send(release)?;
                            let _ = wait.await;
                        }
                        let (mut sender, conn) =
                            handshake(TokioIo::new(TcpStream::connect(target).await?)).await?;
                        tokio::spawn(conn);
                        let response = sender.send_request(request).await?;
                        let after_first = (hold == Some(Stage::FirstFrame)
                            && stage == Stage::Download
                            && !already_paused.swap(true, Ordering::Relaxed))
                        .then(|| pause.clone());
                        Ok::<_, anyhow::Error>(response.map(|body| {
                            StreamBody::new(stream::unfold(
                                (body, after_first, false),
                                |(mut body, mut pause, sent)| async move {
                                    if sent && let Some(pause) = pause.take() {
                                        let (release, wait) = oneshot::channel();
                                        let _ = pause.send(release);
                                        let _ = wait.await;
                                    }
                                    let frame = body.frame().await?;
                                    Some((frame, (body, pause, true)))
                                },
                            ))
                        }))
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(socket), service)
                        .await;
                });
            }
        });
        Ok(Self {
            endpoint,
            calls,
            paused,
        })
    }
}
