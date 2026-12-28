use std::sync::Arc;

use serde_json::{Value, json};
use tracing_subscriber::layer::SubscriberExt as _;
use uuid::Uuid;
use wamn_app::app_config::{
    AppComponent, AppConfig, AppConnection, AppOperation, AppOperationType,
};
use wamn_authentication::authorization::Authorization;
use wamn_connection::bound_http::{
    Attempt, BoundHttp, Call, Observation, Response as HttpResponse,
};
use wamn_connection::connection::ConnectionInvocation;
use wamn_connection::invocation::{ReleaseContext, Scope};
use wamn_identity_protocol::AuthorityClass;
use wamn_package::ConnectionMode;
use wamn_postgres::{ClassCredentials, ProjectConfig, StaticCredentialProvider, WamnPostgres};
use wamn_test_infrastructure::database::Project;

use super::{AppBinding, ConnectionError, ConnectionHttp, InvocationScopes, Request};
use crate::blobstore::event::Event;
use crate::blobstore::file_route::tests::open_file_binding;
use crate::blobstore::file_route::{FileError, FileRefusal, FileRoutes};
use crate::host_policy::CONNECTION_HOST_POLICY;

const PROJECT: &str = "billing";

#[derive(Debug)]
struct NoContent;

#[async_trait::async_trait]
impl BoundHttp for NoContent {
    async fn attempt_observed(
        &self,
        _: &Call<'_>,
        _: Attempt<'_>,
        _: &mut Observation,
    ) -> Result<(HttpResponse, Option<String>), ConnectionError> {
        Ok((
            HttpResponse {
                external_system: None,
                status: 204,
                headers: Vec::new(),
                body: Vec::new(),
            },
            None,
        ))
    }
}

pub(super) async fn fixture_connection(
    transaction: &mut sqlx::PgConnection,
    name: &str,
    integration: &str,
    parameters: Value,
) -> sqlx::Result<Uuid> {
    let id = sqlx::query_scalar(
        "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
         VALUES ($1,$2,'none',uuidv7(),1,uuidv7()) RETURNING id",
    )
    .bind(name)
    .bind(integration)
    .fetch_one(&mut *transaction)
    .await?;
    sqlx::query(
        "INSERT INTO platform.connection_generation(connection_id,generation,parameters)
         VALUES ($1,1,$2)",
    )
    .bind(id)
    .bind(parameters)
    .execute(&mut *transaction)
    .await?;
    Ok(id)
}

fn binding(
    name: &str,
    interface: &str,
    integration: &str,
    id: Uuid,
) -> anyhow::Result<AppConnection> {
    let name: wamn_package::canonical_name::CanonicalName = name.parse()?;
    Ok(AppConnection {
        selector: name.clone().into(),
        name,
        connection_id: id.to_string(),
        mode: ConnectionMode::Write,
        interface: interface.into(),
        integration_type: integration.parse()?,
        runtime_type: wamn_connection_type::RuntimeType::Host,
        target_type: "cloud".into(),
    })
}

pub(crate) fn project_pools(database: &Project) -> anyhow::Result<Arc<WamnPostgres>> {
    project_pools_for(database, PROJECT.parse()?)
}

pub(super) fn project_pools_for(
    database: &Project,
    project: wamn_registry::ProjectId,
) -> anyhow::Result<Arc<WamnPostgres>> {
    let login = database.login_url(
        wamn_identity_protocol::workload_role::WorkloadRoleFamily::Platform.login_name(),
    )?;
    let mut provider = StaticCredentialProvider::default();
    provider.insert(
        project,
        ProjectConfig {
            credentials: ClassCredentials::default().with_class(AuthorityClass::Platform, login),
            guest_pool_max_size: 1,
            platform_pool_max_size: 2,
            wait_timeout_ms: 2000,
            statement_timeout_ms: 5000,
        },
    );
    Ok(Arc::new(WamnPostgres::with_provider(Arc::new(provider))))
}

fn probe_app(
    connections: Vec<AppConnection>,
    operation: wamn_package::canonical_name::CanonicalName,
) -> anyhow::Result<AppConfig> {
    Ok(AppConfig {
        org: "acme".parse()?,
        project: PROJECT.parse()?,
        env: "dev".parse()?,
        app: "probe".parse()?,
        grant_cache_seconds: 60,
        screen_topics: std::collections::BTreeMap::new(),
        connections: Vec::new(),
        components: vec![AppComponent {
            name: "probe".into(),
            package: "probe".parse()?,
            base_packages: std::collections::BTreeSet::new(),
            digest: wamn_digest::bytes_sha256(b"probe"),
            connections,
            schema: None,
            edge_connections: false,
            written_join_order: false,
            operations: [(
                operation,
                AppOperation {
                    handler: None,
                    component: "probe".into(),
                    public: true,
                    read_models: None,
                    host_transaction: false,
                    type_: Some(AppOperationType::Read),
                    idempotency_key: None,
                    envelope_maximum: None,
                    signed_result: None,
                },
            )]
            .into(),
        }],
    })
}

fn probe_http(
    scopes: Arc<InvocationScopes>,
    transport: Arc<dyn BoundHttp>,
    app: Arc<AppConfig>,
) -> ConnectionHttp {
    let mut http = ConnectionHttp::new(scopes, transport, &CONNECTION_HOST_POLICY);
    http.component = Some("probe".into());
    http.apps.write().unwrap().insert(
        "probe".into(),
        AppBinding {
            workload: "fixture".into(),
            app,
        },
    );
    http
}

fn bound_http(
    authorization: Authorization,
    connections: Vec<AppConnection>,
    transport: Arc<dyn BoundHttp>,
) -> anyhow::Result<(ConnectionHttp, Arc<ReleaseContext>)> {
    let operation: wamn_package::canonical_name::CanonicalName = "probe".parse()?;
    bound_app(authorization, probe_app(connections, operation)?, transport)
}

fn bound_app(
    authorization: Authorization,
    app: AppConfig,
    transport: Arc<dyn BoundHttp>,
) -> anyhow::Result<(ConnectionHttp, Arc<ReleaseContext>)> {
    let operation = "probe".parse()?;
    let app = Arc::new(app);
    let facts = Arc::new(authorization).facts(Arc::clone(&app))?;
    let scopes = Arc::new(InvocationScopes::default());
    let context = Arc::new(ReleaseContext::new(Arc::clone(&app), facts)?);
    scopes.update::<Scope, _>("scope", |scope| {
        scope.context = Some(Arc::clone(&context));
        scope.invocation = Some(ConnectionInvocation::for_operation(&app, &operation).unwrap());
    });
    let http = probe_http(scopes, transport, app);
    Ok((http, context))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn inactive_connections_refuse_warm_runtime_bindings() -> anyhow::Result<()> {
    let database = wamn_test_infrastructure::database::project().await?;
    let mut project = database.admin().await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut project).await?;
    let http_id = fixture_connection(&mut tx, "web", "http", json!({})).await?;
    let modbus_id = fixture_connection(&mut tx, "device", "modbus", json!({})).await?;
    let store_id = fixture_connection(
        &mut tx,
        "files",
        "gcs",
        json!({"provider":"gcs","container":"wamn-test","prefix":"files"}),
    )
    .await?;
    tx.commit().await?;

    let pools = project_pools(&database)?;
    let (http, context) = bound_http(
        Authorization::new(Arc::clone(&pools)),
        vec![
            binding("web", "wamn:connection/http", "http", http_id)?,
            binding("files", "wasmcloud:blobstore", "gcs", store_id)?,
        ],
        Arc::new(NoContent),
    )?;
    let app = &context.release;
    let facts = &context.connections;
    let storage = Arc::new(wamn_blobstore::client::ObjectStorage::default());
    let files = FileRoutes::new(Arc::clone(&context), pools, Arc::clone(&storage));
    let request = || Request {
        requirement: "web".into(),
        method: "GET".into(),
        path_and_query: "/".into(),
        headers: Vec::new(),
        body: None,
        idempotency_key: None,
    };
    let blobstore = crate::blobstore::WamnBlobstore::new(Arc::clone(&http.scopes), storage);
    let file_binding = "files".parse()?;
    assert_eq!(http.send("scope", request()).await?.status, 204);
    assert!(
        crate::integrations::begin_fixture(facts, modbus_id)
            .await?
            .is_ok()
    );
    let mut open = Event::new("get-container", None);
    blobstore.identify("scope", &mut open);
    let container = blobstore.open("scope", &file_binding, &mut open).await?;
    drop(open);
    open_file_binding(&files, &app.app, &file_binding).await?;

    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut project).await?;
    sqlx::query("UPDATE platform.connection SET active=false WHERE id = ANY($1)")
        .bind([http_id, modbus_id, store_id])
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    assert!(matches!(
        http.send("scope", request()).await,
        Err(ConnectionError::Unbound)
    ));
    assert!(
        crate::integrations::begin_fixture(facts, modbus_id)
            .await?
            .is_err()
    );
    let mut open = Event::new("get-container", None);
    blobstore.identify("scope", &mut open);
    assert!(
        blobstore
            .open("scope", &file_binding, &mut open)
            .await
            .is_err()
    );
    drop(open);
    assert!(matches!(
        container.put("item", Vec::new()).await,
        Err(wamn_blobstore::store::StoreError::Refused { .. })
    ));
    assert!(matches!(
        open_file_binding(&files, &app.app, &file_binding).await,
        Err(FileError {
            refusal: Some(FileRefusal::BindingRefused),
            ..
        })
    ));

    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn bound_http_logs_the_application_and_payload_without_the_api_key() -> anyhow::Result<()> {
    use http_body_util::{BodyExt as _, Full};
    use hyper_util::rt::TokioIo;
    use wamn_connection::connection_credentials::credential_context;

    const STATUS: u16 = 422;
    const REQUEST: &str = "submit";
    const RESPONSE: &str = "invalid input";
    const HEADER: &str = "x-provider-key";

    let database = wamn_test_infrastructure::database::project().await?;
    // Select the default route's interface because local targets refuse loopback.
    let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
    socket.connect("192.0.2.1:9")?;
    let listener = tokio::net::TcpListener::bind((socket.local_addr()?.ip(), 0)).await?;
    let address = listener.local_addr()?;

    let key = Uuid::new_v4().to_string();
    let credential = Uuid::new_v4();
    let envelope = wamn_key::from_secret(&[7; 32])?;
    let encrypted = envelope
        .encrypt(
            &serde_json::to_vec(&json!({"key": key}))?,
            &credential_context(credential),
        )
        .await?;
    let mut project = database.admin().await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut project).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id,log_payload)
         VALUES ('web','http','api_key',uuidv7(),1,uuidv7(),true) RETURNING id",
    )
    .fetch_one(&mut *tx).await?;
    sqlx::query("INSERT INTO platform.credential(id,connection_id) VALUES ($1,$2)")
        .bind(credential)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO platform.credential_value(credential_id,ciphertext,nonce,wrapped_key,key_id)
         VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(credential)
    .bind(encrypted.ciphertext)
    .bind(encrypted.nonce)
    .bind(encrypted.wrapped_key)
    .bind(encrypted.key_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO platform.connection_generation(connection_id,generation,parameters,credential_id)
         VALUES ($1,1,$2,$3)",
    )
    .bind(id)
    .bind(json!({
        "primary-authority": format!("http://{address}/"),
        "tls-verification": "disabled",
        "auth": {"in": "header", "name": HEADER},
    }))
    .bind(credential).execute(&mut *tx).await?;
    tx.commit().await?;

    let mut web = binding("web", "wamn:connection/http", "http", id)?;
    web.target_type = "local".into();
    let (http, context) = bound_http(
        Authorization::new(project_pools(&database)?)
            .with_oauth_encryption(Some(Arc::new(envelope))),
        vec![web],
        Arc::new(wamn_http::transport::HttpTransport::new()?),
    )?;
    let server = async {
        let (tcp, _) = listener.accept().await?;
        let service =
            hyper::service::service_fn(|request: hyper::Request<hyper::body::Incoming>| async {
                assert!(
                    request
                        .headers()
                        .get(HEADER)
                        .is_some_and(|value| value == key.as_str())
                );
                request.into_body().collect().await?;
                Ok::<_, anyhow::Error>(
                    hyper::Response::builder()
                        .status(STATUS)
                        .body(Full::new(bytes::Bytes::from_static(RESPONSE.as_bytes())))?,
                )
            });
        hyper::server::conn::http1::Builder::new()
            .keep_alive(false)
            .serve_connection(TokioIo::new(tcp), service)
            .await?;
        Ok::<_, anyhow::Error>(())
    };
    let request = Request {
        requirement: "web".into(),
        method: "POST".into(),
        path_and_query: "/notify".into(),
        headers: Vec::new(),
        body: Some(REQUEST.as_bytes().to_vec()),
        idempotency_key: None,
    };
    let (tx, lines) = std::sync::mpsc::channel();
    let layer = wamn_log_event::JsonLayer {
        service: "host",
        writer: move |line: Vec<u8>| tx.send(line).unwrap(),
    };
    let subscriber = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    let call = async { Ok::<_, anyhow::Error>(http.send("scope", request).await?) };
    let (response, ()) = tokio::try_join!(call, server)?;
    drop(subscriber);
    assert_eq!(response.status, STATUS);

    let mut events = Vec::new();
    for line in lines.try_iter() {
        assert!(!std::str::from_utf8(&line)?.contains(&key));
        let event: Value = serde_json::from_slice(&line)?;
        if event["message"] == "connection call" {
            events.push(event);
        }
    }
    let [event] = events.as_slice() else {
        anyhow::bail!("expected one connection call event, got {}", events.len());
    };
    let app = &context.release;
    assert_eq!(event["audience"], "application");
    assert_eq!(event["org"], app.org.as_str());
    assert_eq!(event["env"], app.env.as_str());
    assert_eq!(event["project"], app.project.as_str());
    assert_eq!(event["app"], app.app.as_str());
    assert_eq!(event["connection_id"], id.to_string());
    assert_eq!(event["severity"], "warn");
    let fields: Value = serde_json::from_str(event["fields_json"].as_str().unwrap())?;
    assert_eq!(fields["status"], STATUS);
    assert_eq!(event["request_body"], REQUEST);
    assert_eq!(event["response_body"], RESPONSE);
    assert_eq!(fields["request_body_disposition"], "present");
    assert_eq!(fields["response_body_disposition"], "present");
    assert_eq!(fields["request_body_size"], REQUEST.len());
    assert_eq!(fields["response_body_size"], RESPONSE.len());
    Ok(())
}

pub(crate) fn store_fixture(
    authorization: Authorization,
    endpoint: Option<url::Url>,
    id: Uuid,
) -> anyhow::Result<crate::blobstore::WamnBlobstore> {
    let (http, _) = bound_http(
        authorization,
        vec![binding("files", "wasmcloud:blobstore", "s3", id)?],
        Arc::new(NoContent),
    )?;
    Ok(crate::blobstore::WamnBlobstore::new(
        http.scopes,
        Arc::new(wamn_blobstore::client::ObjectStorage::new(endpoint)),
    ))
}

#[derive(Debug)]
struct LostAnswer(std::sync::mpsc::Sender<(String, Option<String>)>);

#[async_trait::async_trait]
impl BoundHttp for LostAnswer {
    async fn attempt_observed(
        &self,
        call: &Call<'_>,
        _: Attempt<'_>,
        observed: &mut Observation,
    ) -> Result<(HttpResponse, Option<String>), ConnectionError> {
        let request = call.request;
        if request.path_and_query == "/unsent" {
            return Err(ConnectionError::Timeout);
        }
        observed.dispatched = true;
        self.0
            .send((request.method.clone(), request.idempotency_key.clone()))
            .unwrap();
        Err(ConnectionError::ResponseLost)
    }
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn lost_http_answers_keep_only_unkeyed_post_claims() -> anyhow::Result<()> {
    use crate::operation::WorkflowNode;
    use wamn_app::ingress::{AuthenticatedCaller, CredentialType};
    use wamn_connection::connection::GraphPosition;
    use wamn_engine::operation::node_types::Emission;

    let db = wamn_test_infrastructure::database::project().await?;
    let mut admin = db.admin().await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    let id = fixture_connection(&mut tx, "web", "http", json!({})).await?;
    tx.commit().await?;
    let store = Arc::new(wamn_test_infrastructure::database::local_store(&db)?);
    let auth = Arc::new(Authorization::new(Arc::clone(&store)));
    let host = Arc::new(crate::OperationHost::new(store, auth, 4096, Arc::default()));
    let operation: wamn_package::canonical_name::CanonicalName =
        "fixture:probe/send@1.0.0".parse()?;
    let web = binding("web", "wamn:connection/http", "http", id)?;
    let mut app = probe_app(vec![web], operation.clone())?;
    let policy = app.components[0].operations.get_mut(&operation).unwrap();
    policy.public = false;
    policy.type_ = Some(AppOperationType::Write);
    let app = Arc::new(app);
    host.bind_entry_instance("fixture", "probe", Arc::clone(&app))?;
    let (sent, calls) = std::sync::mpsc::channel();
    let http = &probe_http(Arc::clone(&host.scopes), Arc::new(LostAnswer(sent)), app);
    let caller = AuthenticatedCaller::new(
        "probe".parse()?,
        Uuid::new_v4().into(),
        CredentialType::Session,
        false,
        std::collections::HashSet::new(),
        None,
    );
    let input = json!([
        {"request_id":"post","method":"POST"},
        {"request_id":"put","method":"PUT"},
        {"request_id":"keyed","method":"POST","key":"order"},
        {"request_id":"unsent","method":"POST"}
    ]);
    for (post_code, first) in [("outcome-unknown", true), ("in-progress", false)] {
        let node = WorkflowNode {
            route: "probe",
            sibling: "probe",
            operation: &operation,
            caller: caller.clone(),
            position: GraphPosition {
                graph_hash: wamn_digest::bytes_sha256(b"probe"),
                app: "probe".parse()?,
                graph_id: "graph".parse()?,
                graph_version: 1,
                node_id: "send".parse()?,
                occurrence: 0,
                configuration: Arc::default(),
            },
            workflow_run: None,
            depth: 0,
        };
        let result = host
            .dispatch_workflow_node(
                node,
                input.to_string(),
                tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION,
                |scope, payload| {
                    let scope = scope.to_owned();
                    async move {
                        let [item]: [Value; 1] = serde_json::from_str(&payload)?;
                        let id = item["request_id"].as_str().unwrap();
                        let request = Request {
                            requirement: "web".into(),
                            method: item["method"].as_str().unwrap().into(),
                            path_and_query: format!("/{id}"),
                            headers: vec![],
                            body: None,
                            idempotency_key: item["key"].as_str().map(String::from),
                        };
                        let error = http.send(&scope, request).await.unwrap_err();
                        if id == "unsent" {
                            assert!(matches!(error, ConnectionError::Timeout));
                        } else {
                            assert!(matches!(error, ConnectionError::ResponseLost));
                        }
                        Ok(Ok(Emission {
                            port: None,
                            payload: json!([{"request_id":id,"error":{"code":"retry"}}])
                                .to_string(),
                        }))
                    }
                },
            )
            .await?
            .unwrap();
        let answers: [Value; 4] = serde_json::from_str(&result.payload)?;
        assert_eq!(answers[0]["error"]["code"], post_code);
        for answer in &answers[1..] {
            assert_eq!(answer["error"]["code"], "retry");
        }
        if first {
            assert_eq!(calls.try_recv()?, ("POST".into(), None));
        }
        assert_eq!(calls.try_recv()?, ("PUT".into(), None));
        assert_eq!(calls.try_recv()?, ("POST".into(), Some("order".into())));
        assert!(calls.try_recv().is_err());
    }
    Ok(())
}

mod edge;
