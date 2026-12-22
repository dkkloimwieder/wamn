//! Anonymous writes replay the first answer without calling the guest again.

#[path = "support/platform.rs"]
mod platform;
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
use wamn_digest::{Digest, bytes_sha256, canonical_json_bytes};
use wamn_edge_document::edge_bundle::{BUNDLE_FILE_NAME, EdgeBundle, EdgeGrants, GRANTS_FILE_NAME};
use wamn_edge_document::{RELEASE_MANIFEST_FILE_NAME, ServingManifest};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/edge-device");
const ROUTE_HOST: &str = "edge.localhost";

fn copy_unregistered_bundle(directory: &Path) -> Digest {
    for entry in std::fs::read_dir(FIXTURE).expect("read the fixture directory") {
        let entry = entry.expect("read a fixture entry");
        std::fs::copy(entry.path(), directory.join(entry.file_name()))
            .expect("copy a fixture file");
    }

    let manifest_path = directory.join(RELEASE_MANIFEST_FILE_NAME);
    let bytes = std::fs::read(&manifest_path).expect("read the copied manifest");
    let mut manifest: ServingManifest = serde_json::from_slice(&bytes).expect("parse the manifest");
    for attachment in manifest.attachments.values_mut() {
        attachment.registered_operation = None;
    }
    manifest.components = std::mem::take(&mut manifest.components)
        .into_iter()
        .map(|mut component| {
            for operation in component.descriptor.operations.values_mut() {
                operation.registered_operation = None;
                operation.committed_result_schema = None;
            }
            component
        })
        .collect();
    let manifest = manifest.canonical_bytes();
    std::fs::write(manifest_path, &manifest).expect("write the unregistered manifest");

    let grants = canonical_json_bytes(&json!(EdgeGrants::default()));
    std::fs::write(directory.join(GRANTS_FILE_NAME), &grants).expect("write the empty grants");

    let bundle_path = directory.join(BUNDLE_FILE_NAME);
    let bytes = std::fs::read(&bundle_path).expect("read the copied bundle");
    let mut bundle: EdgeBundle = serde_json::from_slice(&bytes).expect("parse the bundle");
    bundle.manifest = bytes_sha256(&manifest);
    bundle.grants = bytes_sha256(&grants);
    let bundle = canonical_json_bytes(&json!(bundle));
    std::fs::write(bundle_path, &bundle).expect("write the unregistered bundle");
    bytes_sha256(&bundle)
}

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
async fn anonymous_writes_replay_once_and_questions_call_the_platform_directly() {
    let observed = Arc::new(Observed::default());
    tracing::subscriber::set_global_default(
        tracing_subscriber::registry().with(ObserveEdge(Arc::clone(&observed))),
    )
    .expect("install the subscriber for this test process");

    let directory = tempfile::tempdir().expect("create the edge run directory");
    let (mut server, _token) = platform::Platform::new(directory.path()).await;
    let task = server.start();
    let config = directory.path().join("edge.toml");
    let digest = copy_unregistered_bundle(directory.path());
    std::fs::write(
        &config,
        format!(
            r#"
[target]
org = "org-a"
project = "plant"
env = "edge"

[release]
dir = "{dir}"
digest = "{digest}"

[store]
db = "{db}"

[http]
route_host = "{ROUTE_HOST}"
listen = "127.0.0.1:0"
{}
"#,
            server.config,
            dir = directory.path().display(),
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
    let key = "reading-1";
    let captured_at = "2026-11-30T00:00:00.000000Z";
    let payload = Bytes::from(
        json!([{"request_id": key, "value": {"frame": "12.5 kg", "captured_at": captured_at}}])
            .to_string(),
    );
    let post = async || {
        let request = Request::post(format!("http://{addr}/reading/send-anonymous"))
            .header("host", ROUTE_HOST)
            .header("content-type", "application/json")
            .header("connection", "close")
            .body(Full::new(payload.clone()))
            .expect("build the reading request");
        let response = client.request(request).await.expect("post the reading");
        let (parts, body) = response.into_parts();
        let body = body.collect().await.expect("read the answer").to_bytes();
        assert_eq!(parts.status, StatusCode::OK, "{}", body.escape_ascii());
        serde_json::from_slice::<Value>(&body).expect("parse the reading answer")
    };
    let (first, replay) = tokio::time::timeout(Duration::from_secs(30), async {
        (post().await, post().await)
    })
    .await
    .expect("the edge answers both requests");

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
    assert_eq!(answer["value"]["status"], 202);
    let call = server.next().await;
    assert_eq!(call.body[0]["request_id"], key);
    call.accept();
    let ask = async |id: &str| {
        let request = Request::post(format!("http://{addr}/counter/ask-anonymous"))
            .header("host", ROUTE_HOST)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(
                json!([{"request_id":id,"value":{"id":"one"}}]).to_string(),
            )))
            .unwrap();
        let response = client.request(request).await.unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    let (answer, ()) = tokio::join!(ask("question"), async {
        let call = server.next().await;
        assert!(call.authorized);
        assert_eq!(call.path, "/plant/app/api/counter/get?id=%22one%22");
        call.answer(200, json!([{"value":{"label":"result"}}]));
    });
    assert_eq!(answer[0]["value"]["label"], "result", "{answer}");
    task.abort();
    let _ = task.await;
    let error = ask("offline").await;
    assert!(error[0].get("error").is_some(), "{error}");
    drop(client);
    edge.stop().await.expect("stop the edge");
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(directory.path().join("edge.db"))
        .read_only(true);
    let store = sqlx::SqlitePool::connect_with(options).await.unwrap();
    let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pending_request)")
        .fetch_one(&store)
        .await
        .unwrap();
    assert!(!pending);
    store.close().await;
}
