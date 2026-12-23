//! Signed requests through the pinned ingress component and the device host.
use serde_json::{Value, json};
use std::{collections::HashSet, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
    sync::{Notify, mpsc},
};
use tracing_subscriber::{Layer as _, filter::filter_fn, layer::SubscriberExt as _};
use wamn_app::ingress::{
    AuthRejection, AuthenticatedCaller, AuthenticationRequest, CredentialHeader, CredentialType,
    RouteAuthenticator, RoutePolicy, RouteProvider, SignatureFailure, SignatureObservation,
    SignedConnection, signature_unauthorized,
};
use wamn_digest::{bytes_sha256, canonical_json_bytes};
use wamn_edge_document::{
    RELEASE_MANIFEST_FILE_NAME, ServingManifest,
    edge_bundle::{BUNDLE_FILE_NAME, EdgeBundle},
};
use wamn_engine::{
    entry_operation::operation::{self, Refusal},
    ingress::{CallerResource, IngressRouting},
    invocation_scope::InvocationScopes,
    operation::node_types::{Emission, NodeContext, NodeError},
};
use wamn_log_event::{JsonLayer, Severity};
use wamn_package::{AttachmentAuthPolicy, canonical_name::CanonicalName};
use wamn_routes::http_route_data::RouteDefinition;
use wash_runtime::{
    engine::{
        ctx::{ActiveCtx, extract_active_ctx},
        workload::WorkloadItem,
    },
    host::{HostApi as _, HostBuilder, http::Ingress},
    plugin::{HostPlugin, WitInterfaces},
    types::{Component, Workload, WorkloadStartRequest, WorkloadState},
    wasmtime::{
        Result as HostResult,
        component::{Accessor, HasData, Resource},
    },
    wit::{WitInterface, WitWorld},
};

const HOST: &str = "edge.localhost";
static WAITING: Notify = Notify::const_new();
#[derive(Debug)]
struct Routes {
    target: wamn_registry::ProjectEnvKey,
    definition: RouteDefinition,
    policy: AttachmentAuthPolicy,
}

impl Routes {
    fn new() -> Self {
        let auth_policy =
            json!({"modes":["signature"],"header":"X-Mac","credential":"org:acme:webhook"});
        Self {
            target: wamn_registry::project_env_key(
                &"acme".parse().unwrap(),
                &"billing".parse().unwrap(),
                &"dev".parse().unwrap(),
            ),
            policy: wamn_package::parse_attachment_auth_policy(&auth_policy).unwrap(),
            definition: RouteDefinition {
                attachment_id: "hook".into(),
                method: "POST".into(),
                path: "/hook".into(),
                sealed_operation_id: "shop:orders/read@1.0.0".into(),
                body_limit: 1024,
                cache_control: None,
                idempotency_rule: None,
                etag_inputs: None,
                operation_deadline_ms: 30_000,
                read_limits: None,
                auth_policy,
            },
        }
    }
}

impl RouteProvider for Routes {
    fn lookup(&self, method: &str, path: &str) -> Option<&RouteDefinition> {
        (method == self.definition.method && path == self.definition.path)
            .then_some(&self.definition)
    }
    fn definition(&self, id: &CanonicalName) -> Option<&RouteDefinition> {
        (self.definition.attachment_id == id.as_str()).then_some(&self.definition)
    }
    fn target(&self) -> &wamn_registry::ProjectEnvKey {
        &self.target
    }
    fn route(&self, id: &CanonicalName) -> Option<RoutePolicy<'_>> {
        self.definition(id).map(|_| RoutePolicy {
            policy: &self.policy,
        })
    }
}

#[async_trait::async_trait]
impl RouteAuthenticator for Routes {
    async fn inactive(&self, _: &wamn_registry::ProjectEnvKey) -> anyhow::Result<bool> {
        Ok(false)
    }
    async fn authenticate(
        &self,
        request: AuthenticationRequest<'_>,
        observed: &mut SignatureObservation,
    ) -> Result<Option<AuthenticatedCaller>, AuthRejection> {
        observed.connection = Some(SignedConnection {
            credential_header: CredentialHeader::None,
            integration_type: "http".parse().unwrap(),
            log_level: Severity::Info,
            log_payload: true,
        });
        let mac = request
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("x-mac"))
            .map(|h| h.value.as_str());
        if mac == Some("wait") {
            WAITING.notify_one();
            return std::future::pending().await;
        }
        if mac != Some("accepted") {
            observed.failure = Some(SignatureFailure::InvalidSignature);
            return Err(signature_unauthorized());
        }
        Ok(Some(AuthenticatedCaller::new(
            request.attachment_id.clone(),
            uuid::Uuid::new_v4().into(),
            CredentialType::Connection,
            true,
            HashSet::new(),
            None,
        )))
    }
}

#[derive(Debug)]
struct Operations {
    scopes: Arc<InvocationScopes>,
    routes: Arc<Routes>,
}

#[async_trait::async_trait]
impl HostPlugin for Operations {
    fn id(&self) -> &'static str {
        "test-operations"
    }
    fn world(&self) -> WitWorld {
        WitWorld {
            imports: HashSet::from([WitInterface::from("wamn:operation/operation@0.1.0")]),
            exports: HashSet::new(),
        }
    }
    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        _: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        self.scopes
            .bind_routes(item.id(), Arc::clone(&self.routes) as _);
        operation::add_to_linker::<_, wamn_engine::ingress::ObservedOperation<Self>>(
            item.linker()?,
            extract_active_ctx,
        )?;
        Ok(())
    }
}
impl HasData for Operations {
    type Data<'a> = ActiveCtx<'a>;
}
impl<T: Send + 'static> operation::HostWithStore<T> for Operations {
    fn authorize(
        _: &Accessor<T, Self>,
        _: Option<Resource<CallerResource>>,
        _: String,
    ) -> impl Future<Output = HostResult<Result<(), Refusal>>> {
        std::future::ready(Ok(Ok(())))
    }
    async fn invoke(
        _: &Accessor<T, Self>,
        _: String,
        _: NodeContext,
        input: String,
    ) -> HostResult<Result<Emission, NodeError>> {
        let payload = match input.as_str() {
            "1" => "invalid",
            "3" => return Ok(Err(NodeError::Cancelled)),
            "2" => {
                WAITING.notify_one();
                std::future::pending().await
            }
            _ => "[]",
        };
        Ok(Ok(Emission {
            payload: payload.into(),
            port: None,
        }))
    }
    fn sign_result(
        _: &Accessor<T, Self>,
        payload: String,
    ) -> impl Future<Output = HostResult<Result<String, NodeError>>> {
        std::future::ready(Ok(Ok(payload)))
    }
    fn finish_read(_: &Accessor<T, Self>) -> impl Future<Output = HostResult<Result<(), Refusal>>> {
        std::future::ready(Ok(Ok(())))
    }
    fn wal_position(
        _: &Accessor<T, Self>,
    ) -> impl Future<Output = HostResult<Result<String, Refusal>>> {
        std::future::ready(Ok(Err(Refusal::NotBegun)))
    }
    fn invoke_write(
        _: &Accessor<T, Self>,
        _: Option<Resource<CallerResource>>,
        _: String,
        _: String,
        _: NodeContext,
        _: String,
    ) -> impl Future<Output = HostResult<Result<Result<String, NodeError>, Refusal>>> {
        std::future::ready(Ok(Err(Refusal::UnknownOperation)))
    }
}

async fn post(addr: SocketAddr, path: &str, mac: &str, body: &str) -> anyhow::Result<TcpStream> {
    let mut stream = TcpStream::connect(addr).await?;
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {HOST}\r\nX-Mac: {mac}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await?;
    Ok(stream)
}

async fn response(mut stream: TcpStream, status: u16) -> anyhow::Result<()> {
    let mut text = String::new();
    stream.read_to_string(&mut text).await?;
    assert_eq!(
        text.split_whitespace().nth(1).unwrap().parse::<u16>()?,
        status,
        "{text}"
    );
    Ok(())
}

async fn guest(lines: &mut mpsc::UnboundedReceiver<Value>) -> anyhow::Result<()> {
    let routes = Arc::new(Routes::new());
    let scopes = Arc::new(InvocationScopes::default());
    let routing = IngressRouting::new(Arc::clone(&scopes), wamn_plugin::inbound::write)
        .with_authenticator(Arc::clone(&routes) as _);
    let (_stop, stopped) = tokio::sync::watch::channel(false);
    let ingress = Arc::new(
        Ingress::builder(
            wamn_engine::expected_router::expected_host_router(Some(HOST), stopped),
            "127.0.0.1:0".parse()?,
        )
        .build()
        .await?,
    );
    let addr = ingress.addr();
    let host = HostBuilder::default()
        .with_engine(wamn_engine::build_engine(&[])?)
        .with_plugin(Arc::clone(&scopes) as Arc<dyn HostPlugin>)?
        .with_plugin(Arc::new(routing))?
        .with_plugin(Arc::new(Operations { scopes, routes }))?
        .with_http_handler(ingress)
        .build()?
        .start()
        .await?;
    let mut handler = WitInterface::from("wasi:http/handler@0.3.0");
    handler.config.insert("host", HOST);
    let started = host
        .workload_start(WorkloadStartRequest {
            workload_id: "ingress".into(),
            workload: Workload {
                name: "ingress".into(),
                namespace: "dev".into(),
                owner: None,
                plugin_secrets: vec![],
                annotations: std::collections::HashMap::new(),
                service: None,
                volumes: vec![],
                components: vec![Component {
                    name: "ingress".into(),
                    bytes: bytes::Bytes::from_static(include_bytes!(
                        "fixtures/edge-device/ingress.wasm"
                    )),
                    ..Default::default()
                }],
                host_interfaces: vec![
                    handler,
                    WitInterface::from("wamn:ingress/routing@0.1.0"),
                    WitInterface::from("wamn:operation/operation@0.1.0"),
                ],
            },
        })
        .await?;
    assert_eq!(
        started.workload_status.workload_state,
        WorkloadState::Running,
        "{:?}",
        started.workload_status
    );
    for (mac, body, status, outcome) in [
        ("rejected", "private", 401, "unauthenticated"),
        ("accepted", "{", 400, "responded"),
        ("accepted", "1", 500, "responded"),
        ("accepted", "0", 200, "responded"),
        ("accepted", "3", 503, "responded"),
    ] {
        response(post(addr, "/hook", mac, body).await?, status).await?;
        let line = lines.recv().await.unwrap();
        let fields: Value = serde_json::from_str(line["fields_json"].as_str().unwrap())?;
        assert_eq!(fields["outcome"], outcome);
        assert_eq!(fields["status"], status);
        if status == 503 {
            assert_eq!(fields["failure"], "cancelled");
        }
        if status == 401 {
            assert_eq!(fields["failure"], "invalid_signature");
            assert!(!line.to_string().contains("private"));
        } else {
            assert_eq!(line["request_body"], body);
        }
        assert!(lines.is_empty());
    }
    // Disconnect once during authentication and once inside the operation.
    for (mac, body, disposition) in [
        ("wait", "private", "unauthenticated"),
        ("accepted", "2", "present"),
    ] {
        let stream = post(addr, "/hook", mac, body).await?;
        WAITING.notified().await;
        drop(stream);
        let line = lines.recv().await.unwrap();
        let fields: Value = serde_json::from_str(line["fields_json"].as_str().unwrap())?;
        assert_eq!(fields["outcome"], "unfinished");
        assert!(fields.get("status").is_none());
        assert_eq!(fields["request_body_disposition"], disposition);
        assert!(lines.is_empty());
    }
    host.stop().await?;
    assert!(lines.is_empty());
    Ok(())
}

async fn device(lines: &mut mpsc::UnboundedReceiver<Value>) -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    for entry in std::fs::read_dir(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/edge-device"
    ))? {
        let entry = entry?;
        std::fs::copy(entry.path(), root.join(entry.file_name()))?;
    }
    let manifest_path = root.join(RELEASE_MANIFEST_FILE_NAME);
    let mut manifest: ServingManifest = serde_json::from_slice(&std::fs::read(&manifest_path)?)?;
    manifest
        .attachments
        .get_mut("reading-send-anonymous")
        .unwrap()
        .auth_policy = Routes::new().definition.auth_policy;
    let manifest = manifest.canonical_bytes();
    std::fs::write(manifest_path, &manifest)?;
    let path = root.join(BUNDLE_FILE_NAME);
    let mut bundle: EdgeBundle = serde_json::from_slice(&std::fs::read(&path)?)?;
    bundle.manifest = bytes_sha256(&manifest);
    let bundle = canonical_json_bytes(&json!(bundle));
    std::fs::write(path, &bundle)?;
    let digest = bytes_sha256(&bundle);
    let config = root.join("edge.toml");
    std::fs::write(
        &config,
        format!(
            r#"
[target]
org="org-a"
project="plant"
env="edge"
[release]
dir="{dir}"
digest="{digest}"
[store]
db="{dir}/edge.db"
[http]
route_host="{HOST}"
listen="127.0.0.1:0"
[connection.platform]
type="http"
url="https://127.0.0.1"
token_file="/missing"
[connection.readings]
type="http"
url="https://127.0.0.1"
token_file="/missing"
store_and_forward=true
{devices}
"#,
            devices = include_str!("support/devices.toml"),
            dir = root.display()
        ),
    )?;
    let edge = wamn_edge::serve(wamn_edge::EdgeConfig::load(&config)?).await?;
    let start = lines.try_recv()?;
    let fields: Value = serde_json::from_str(start["fields_json"].as_str().unwrap())?;
    let addr = fields["addr"].as_str().unwrap().parse()?;
    response(
        post(addr, "/reading/send-anonymous", "accepted", "{}").await?,
        401,
    )
    .await?;
    edge.stop().await?;
    let line = lines.try_recv()?;
    let fields: Value = serde_json::from_str(line["fields_json"].as_str().unwrap())?;
    assert_eq!(fields["failure"], "unbound_connection");
    assert!(lines.is_empty());
    Ok(())
}

#[tokio::test]
async fn one_connection_event_per_signed_request() -> anyhow::Result<()> {
    let (tx, mut lines) = mpsc::unbounded_channel();
    let layer = JsonLayer {
        service: "edge",
        writer: move |ref line: Vec<u8>| tx.send(serde_json::from_slice(line).unwrap()).unwrap(),
    }
    .with_filter(filter_fn(|meta| {
        meta.target() == wamn_log_event::CONNECTION_TARGET
            || (meta.target() == "wamn_edge::serve" && meta.fields().field("addr").is_some())
    }));
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer))?;
    tokio::time::timeout(Duration::from_secs(60), guest(&mut lines)).await??;
    tokio::time::timeout(Duration::from_secs(60), device(&mut lines)).await??;
    Ok(())
}
