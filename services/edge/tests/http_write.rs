//! Anonymous writes replay the first answer without calling the guest again.

use std::fmt::Debug;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Request, StatusCode};
use hyper_util::{client::legacy::Client, rt::TokioExecutor};
use serde_json::{Value, json};
use tracing::field::{Field, Visit};
use tracing_subscriber::{Layer, layer::SubscriberExt as _};
use wamn_digest::bytes_sha256;
use wamn_edge_document::edge_bundle::BUNDLE_FILE_NAME;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/edge-device");
const ROUTE_HOST: &str = "edge.localhost";

#[derive(Default)]
struct Observed {
    addr: OnceLock<SocketAddr>,
    calls: AtomicUsize,
}

struct ObserveEdge(Arc<Observed>);

impl<S: tracing::Subscriber> Layer<S> for ObserveEdge {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "wamn_edge::serve" {
            event.record(&mut ListenAddress(&self.0.addr));
        }
    }

    fn on_new_span(
        &self,
        span: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if span.metadata().name() == "wamn.operation.call" {
            self.0.calls.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct ListenAddress<'a>(&'a OnceLock<SocketAddr>);

impl Visit for ListenAddress<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "addr" {
            let addr = format!("{value:?}")
                .parse()
                .expect("parse the edge listen address");
            self.0
                .set(addr)
                .expect("the edge reports one listen address");
        }
    }
}

#[tokio::test]
async fn an_anonymous_write_replays_without_calling_the_guest_twice() {
    let observed = Arc::new(Observed::default());
    tracing::subscriber::set_global_default(
        tracing_subscriber::registry().with(ObserveEdge(Arc::clone(&observed))),
    )
    .expect("install the subscriber for this test process");

    let directory = tempfile::tempdir().expect("create the edge run directory");
    let config = directory.path().join("edge.toml");
    let bundle = std::fs::read(Path::new(FIXTURE).join(BUNDLE_FILE_NAME)).expect("read the bundle");
    let digest = bytes_sha256(&bundle);
    std::fs::write(
        &config,
        format!(
            r#"
[target]
org = "org-a"
project = "plant"
env = "edge"

[release]
dir = "{FIXTURE}"
digest = "{digest}"

[store]
db = "{db}"

[http]
route_host = "{ROUTE_HOST}"
listen = "127.0.0.1:0"
"#,
            db = directory.path().join("edge.db").display(),
        ),
    )
    .expect("write the edge configuration");
    let edge =
        wamn_edge::serve(wamn_edge::EdgeConfig::load(&config).expect("read edge configuration"))
            .await
            .expect("start the edge");
    let addr = observed.addr.get().expect("the edge reported its address");
    let client = Client::builder(TokioExecutor::new()).build_http();
    let key = "sample-1";
    let captured_at = "2026-11-30T00:00:00.000000Z";
    let payload = Bytes::from(
        json!([{"request_id": key, "value": {"frame": "12.5 kg", "captured_at": captured_at}}])
            .to_string(),
    );
    let post = async || {
        let request = Request::post(format!("http://{addr}/sample/read-anonymous"))
            .header("host", ROUTE_HOST)
            .header("content-type", "application/json")
            .header("connection", "close")
            .body(Full::new(payload.clone()))
            .expect("build the sample request");
        let response = client.request(request).await.expect("post the sample");
        let (parts, body) = response.into_parts();
        let body = body.collect().await.expect("read the answer").to_bytes();
        assert_eq!(parts.status, StatusCode::OK, "{}", body.escape_ascii());
        serde_json::from_slice::<Value>(&body).expect("parse the sample answer")
    };
    let (first, replay) = tokio::time::timeout(Duration::from_secs(30), async {
        (post().await, post().await)
    })
    .await
    .expect("the edge answers both requests");
    drop(client);

    let answer = &first[0];
    assert_eq!(answer["request_id"], key);
    assert!(
        answer.get("value").is_some() && answer.get("error").is_none(),
        "{answer}"
    );
    assert_eq!(replay, first);
    assert_eq!(
        observed.calls.load(Ordering::Relaxed),
        1,
        "the guest runs once for the repeated key"
    );
    edge.stop().await.expect("stop the edge");
}
