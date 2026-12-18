//! Observe S3 prefixes and object paths without retaining request headers.

use std::net::{SocketAddr, UdpSocket};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Result, ensure};
use hyper::{
    Request, body::Incoming, client::conn::http1::handshake, server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
};
use url::Url;

#[derive(Debug, PartialEq, Eq)]
pub enum Call {
    List(String),
    Get(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    List,
    Download,
}

pub struct Proxy {
    pub endpoint: Url,
    pub calls: mpsc::UnboundedReceiver<Call>,
    pub paused: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
}

impl Proxy {
    pub async fn start(store: &Url, hold: Option<Stage>) -> Result<Self> {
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
        tokio::spawn(async move {
            let already_paused = Arc::new(AtomicBool::new(false));
            while let Ok((socket, _)) = listener.accept().await {
                let record = record.clone();
                let pause = pause.clone();
                let already_paused = Arc::clone(&already_paused);
                tokio::spawn(async move {
                    let service = service_fn(|request: Request<Incoming>| async {
                        let uri = request.uri();
                        let prefix =
                            url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                                .find(|(key, _)| key == "prefix");
                        let stage = if prefix.is_some() {
                            Stage::List
                        } else {
                            Stage::Download
                        };
                        let call = match prefix {
                            Some((_, prefix)) => Call::List(prefix.into_owned()),
                            None => Call::Get(
                                object_store::path::Path::from_url_path(uri.path())?.to_string(),
                            ),
                        };
                        record.send(call)?;
                        if hold == Some(stage) && !already_paused.swap(true, Ordering::Relaxed) {
                            let (release, wait) = oneshot::channel();
                            pause.send(release)?;
                            let _ = wait.await;
                        }
                        let (mut sender, conn) =
                            handshake(TokioIo::new(TcpStream::connect(target).await?)).await?;
                        tokio::spawn(conn);
                        Ok::<_, anyhow::Error>(sender.send_request(request).await?)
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
