//! Exercise the application workload with the prepared guests and real services.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use async_nats::jetstream::{self, consumer::PullConsumer};
use futures_util::StreamExt as _;
use opentelemetry::propagation::TextMapPropagator as _;
use opentelemetry::trace::{TraceContextExt as _, TraceId, TracerProvider as _};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use serde_json::json;
use wamn_app::app_config::{APP_CONFIG, AppConfig};
use wamn_app::ingress::{
    AuthRejection, AuthenticatedCaller, AuthenticationRequest, CredentialType, RouteAuthenticator,
    SignatureObservation,
};
use wamn_env::app_chart::plan;
use wamn_identity_protocol::{PrincipalId, WORKFLOW_USER_NAME, workload_role::WorkloadRoleFamily};
use wamn_package::{OperationType, event_topic::EventSource};
use wamn_plugin::HELD_BYTES;
use wamn_release::publish_release;
use wamn_test_infrastructure::{containers, database, identity};
use wash_runtime::host::{HostApi, HostBuilder, http::Ingress};
use wash_runtime::plugin::{
    HostPlugin, PluginBindingSet, PluginBindings,
    wasmcloud_nats::{PLUGIN_NATS_ID, WasmcloudNats},
};
use wash_runtime::types::{
    Component, LocalResources, Service, Workload, WorkloadStartRequest, WorkloadState,
};
use wash_runtime::wit::WitInterface;

use super::super::{Workflow, delivery::tests::Attempts, handler::subscriptions};

pub(super) fn input(name: &str) -> anyhow::Result<PathBuf> {
    Ok(std::env::var_os(name)
        .with_context(|| format!("missing {name}"))?
        .into())
}

pub(super) struct Fixture {
    pub(super) app: AppConfig,
    pub(super) request: WorkloadStartRequest,
}

/// The workload of the application `name` with the packages in `sources`.
/// `read` names an operation that the app document declares as a read.
pub(super) fn fixture(
    name: &str,
    sources: &[PathBuf],
    read: Option<&str>,
) -> anyhow::Result<Fixture> {
    let mut components = Vec::new();
    let mut packages = BTreeMap::new();
    for source in sources {
        let verified = wamn_release::release_package::verify_package(
            &wamn_component_admission::EngineComponentAdmission,
            source,
        )?;
        let mut manifest = verified.manifest;
        let package = manifest.package.id.clone();
        let deploy = manifest
            .deploy
            .as_mut()
            .context("missing deploy declarations")?;
        for admitted in verified.components {
            let id = &admitted.descriptor().component;
            components.push(Component {
                name: plan::component_name(&package, id),
                bytes: admitted.bytes().to_vec().into(),
                ..Default::default()
            });
            let descriptor = admitted.into_descriptor();
            // The in-process host loads component bytes directly, without OCI.
            deploy.components.insert(
                descriptor.component.clone(),
                wamn_package::manifest::deploy::PublishedComponent {
                    image_digest: descriptor.component_digest,
                    descriptor,
                },
            );
        }
        packages.insert(package, manifest);
    }
    let mut contracts = publish_release::route_contracts(&packages);
    for ((_, operation), contract) in &mut contracts {
        if read == Some(wamn_package::sealed_operation_reference(operation.as_str())) {
            contract.type_ = OperationType::Projection;
            contract.idempotency = None;
        }
    }
    let routes = publish_release::deployment_routes(
        &packages,
        &contracts,
        &name.parse()?,
        &wamn_digest::bytes_sha256(b"release"),
        wamn_app::MAX_HOST_CALL_MS,
    )?;
    let schemas = packages
        .iter()
        .map(|(id, package)| {
            let schema = publish_release::deploy_runtime_schema(package, &packages)?;
            Ok((id, schema))
        })
        .collect::<anyhow::Result<_>>()?;
    let mut operations = BTreeMap::<_, BTreeMap<_, _>>::new();
    for ((package, operation), contract) in contracts {
        let published = plan::PublishedOperation {
            type_: contract.type_,
            idempotency: contract.idempotency,
        };
        operations
            .entry(package)
            .or_default()
            .insert(operation, published);
    }
    let role = plan::roles(
        &packages,
        &plan::Publication {
            routes,
            operations,
            schemas,
        },
        &"acme".parse()?,
        &"billing".parse()?,
        &"dev".parse()?,
        &name.parse()?,
        0,
        &[],
        "",
    )?;
    let config: HashMap<String, String> = serde_json::from_value(role.config.into())?;
    let app: AppConfig = serde_json::from_str(&config[APP_CONFIG])?;
    components.push(Component {
        name: wamn_registry::resource_names::INGRESS_COMPONENT.into(),
        bytes: std::fs::read(input("WAMN_INGRESS_COMPONENT")?)?.into(),
        local_resources: LocalResources {
            config,
            ..Default::default()
        },
        ..Default::default()
    });
    let mut nats = WitInterface::from("wasmcloud:nats/jetstream@0.1.3");
    nats.name = Some("workflow".into());
    let mut http = WitInterface::from("wasi:http/handler@0.3.0");
    http.config.insert("host", name);
    let request = WorkloadStartRequest {
        workload_id: name.into(),
        workload: Workload {
            namespace: "test".into(),
            name: name.into(),
            owner: None,
            plugin_secrets: vec![],
            annotations: HashMap::new(),
            service: Some(Service {
                ports: vec![],
                bytes: std::fs::read(input("WAMN_WORKFLOW_SERVICE_COMPONENT")?)?.into(),
                digest: None,
                local_resources: LocalResources::default(),
                max_restarts: 0,
            }),
            components,
            volumes: vec![],
            host_interfaces: vec![
                nats,
                http,
                WitInterface::from("wamn:workflow/run,node@0.1.0"),
                WitInterface::from("wamn:operation/operation@0.1.0"),
                WitInterface::from("wamn:ingress/routing@0.1.0"),
                WitInterface::from("wamn:log/logging@0.1.0"),
                WitInterface::from("wamn:postgres/types,statements@0.4.0"),
                WitInterface::from("wamn:topic/publisher@0.1.0"),
                WitInterface::from("wamn:connection/http@0.1.0"),
            ],
        },
    };
    Ok(Fixture { app, request })
}

/// Give each request the admin role of one user.
#[derive(Debug)]
struct Admin(PrincipalId);

#[async_trait::async_trait]
impl RouteAuthenticator for Admin {
    async fn inactive(&self, _: &wamn_registry::ProjectEnvKey) -> anyhow::Result<bool> {
        Ok(false)
    }

    async fn authenticate(
        &self,
        request: AuthenticationRequest<'_>,
        _: &mut SignatureObservation,
    ) -> Result<Option<AuthenticatedCaller>, AuthRejection> {
        Ok(Some(AuthenticatedCaller::new(
            request.attachment_id.clone(),
            self.0,
            CredentialType::Pat,
            true,
            HashSet::new(),
            Some("admin".into()),
        )))
    }
}

pub(super) struct Host {
    native: Arc<wash_runtime::host::Host>,
    /// The address of the HTTP routes. The `Host` header selects the application.
    pub(super) routes: SocketAddr,
}

impl Host {
    pub(super) async fn start(&self, request: WorkloadStartRequest) -> anyhow::Result<()> {
        let started = self.native.workload_start(request).await?;
        assert_eq!(
            started.workload_status.workload_state,
            WorkloadState::Running,
            "{}",
            started.workload_status.message
        );
        Ok(())
    }
}

/// Start a host that holds at most `held` bytes of topic messages.
pub(super) async fn host(
    db: &database::Project,
    server: &str,
    broker: &jetstream::Context,
    app: &AppConfig,
    user: PrincipalId,
    held: u32,
) -> anyhow::Result<Host> {
    let pools = Arc::new(database::local_store(db)?);
    let native = Arc::new(wamn_broker::nats::NativeConnection {
        server: server.into(),
        context: tokio::sync::OnceCell::from(Arc::new(broker.clone())),
    });
    let postgres = Arc::new(
        wamn_plugin::OperationHost::new(
            Arc::clone(&pools),
            Arc::new(wamn_authentication::authorization::Authorization::new(
                Arc::clone(&pools),
            )),
            128 << 20,
            Arc::new(wamn_blobstore::client::ObjectStorage::new(None)),
        )
        .with_topic_sender(Arc::new(wamn_plugin::TopicSender::new(
            Arc::clone(&native),
            held,
        ))),
    );
    let operations = Arc::new(wamn_engine::operation::WamnOperation::new(
        Arc::clone(&postgres) as Arc<dyn HostPlugin>,
        Arc::clone(&postgres.scopes),
    ));
    let workflow = Workflow::new(
        Arc::clone(&postgres),
        pools,
        Arc::clone(&operations),
        native,
        Arc::default(),
    );
    let streams = wamn_registry::name::workflow_streams(&app.org, &app.project, &app.env);
    let subjects = wamn_registry::name::workflow_subjects(&app.org, &app.project, &app.env);
    let bindings = PluginBindingSet::new(PLUGIN_NATS_ID).with_binding(
        "workflow",
        [
            ("servers", server),
            ("stream-allow", streams.as_str()),
            ("subject-allow", subjects.as_str()),
        ]
        .into_iter()
        .collect(),
    );
    let (_, stopping) = tokio::sync::watch::channel(false);
    let ingress = Ingress::builder(
        wamn_engine::expected_router::expected_host_router(None, stopping),
        "127.0.0.1:0".parse()?,
    )
    .build()
    .await?;
    let routes = ingress.addr();
    let native = HostBuilder::new()
        .with_engine(wamn_engine::engine::build_engine(&[])?)
        .with_plugin(Arc::new(WasmcloudNats::new()))?
        .with_plugin_bindings(PluginBindings::new().with_plugin(bindings))
        .with_plugin(Arc::new(wamn_plugin::log::Logger::new(Arc::clone(
            &postgres.scopes,
        ))))?
        .with_plugin(Arc::new(
            wamn_engine::ingress::IngressRouting::new(
                Arc::clone(&postgres.scopes),
                wamn_plugin::inbound::write,
            )
            .with_authenticator(Arc::new(Admin(user))),
        ))?
        .with_plugin(Arc::new(
            wamn_plugin::bound_http::ConnectionHttp::new(
                Arc::clone(&postgres.scopes),
                Arc::new(wamn_http::transport::HttpTransport::new()?),
                &wamn_plugin::host_policy::CONNECTION_HOST_POLICY,
            )
            .with_edge(broker.client()),
        ))?
        .with_plugin(operations)?
        .with_plugin(Arc::new(workflow))?
        .with_plugin(postgres)?
        .with_http_handler(Arc::new(ingress))
        .build()?
        .start()
        .await?;
    Ok(Host { native, routes })
}

/// Install a project with the tables and the role of the fixture handlers.
pub(super) async fn project() -> anyhow::Result<(database::Project, sqlx::PgConnection)> {
    let db = database::project().await?;
    let mut admin = db.admin().await?;
    let migrations = input("WAMN_ROLLBACK_FIXTURE_SOURCE")?.join("migrations");
    let tables = [
        "0007_counter_event.sql",
        "0009_topic_message.sql",
        "0011_topic_message_device.sql",
    ]
    .map(|file| std::fs::read_to_string(migrations.join(file)));
    let [counter_event, topic_message, message_device] = tables;
    database::execute(
        &mut admin,
        &format!(
            "CREATE SCHEMA inventory; {} {} {}
        GRANT USAGE ON SCHEMA inventory TO {3};
        GRANT INSERT, SELECT ON inventory.counter_event, inventory.topic_message TO {3};
        GRANT USAGE ON ALL SEQUENCES IN SCHEMA inventory TO {3};",
            counter_event?,
            topic_message?,
            message_device?,
            WorkloadRoleFamily::App.acl_role()
        ),
    )
    .await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    sqlx::query("INSERT INTO platform.role (name) VALUES ('admin')")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((db, admin))
}

/// Start NATS without TLS and accounts.
pub(in super::super) async fn nats() -> anyhow::Result<(containers::Nats, jetstream::Context)> {
    let rendered = containers::render_platform_with(
        json!({"nats":{"config":{
            "cluster":{"enabled":false},"resolver":{"enabled":false},"nats":{"tls":{"enabled":false}}
        }}}),
        &[],
    )?;
    let server = containers::start_nats(&rendered, "").await?;
    let client = server
        .connect_options()
        .require_tls(false)
        .connect(server.url())
        .await?;
    Ok((server, jetstream::new(client)))
}

pub(super) async fn wait_for_pulls(
    broker: &jetstream::Context,
    stream: &str,
    name: &str,
    apps: usize,
) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(40), async {
        let mut poll = tokio::time::interval(Duration::from_millis(100));
        loop {
            poll.tick().await;
            match broker
                .get_consumer_from_stream::<jetstream::consumer::pull::Config, _, _>(name, stream)
                .await
            {
                Ok(c) if c.cached_info().num_waiting >= apps => return anyhow::Ok(()),
                Ok(_) => {}
                Err(error) if super::consumer_missing(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
    })
    .await
    .with_context(|| format!("waiting for pending pulls on {name} (expected at least {apps})"))?
}

const TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

async fn publish(
    broker: &jetstream::Context,
    commit_lsn: u64,
    op: &str,
    depth: u32,
    label: &str,
) -> anyhow::Result<u64> {
    let event = json!({"type":"cdc","op":op,"key":{"id":1},"new":{"label":label},
        "package_id":"platform_fixture","entity":"counter","table":"counter",
        "identity":{"system_id":1,"timeline":1,"commit_lsn":commit_lsn,"row_ordinal":0},
        "txid":7,"commit_ts":"2026-08-15T12:00:00Z","depth":depth});
    let mut headers = async_nats::HeaderMap::new();
    // Coordinate zero deliberately disagrees with the header.
    let id = if commit_lsn == 0 {
        "wrong".into()
    } else {
        format!("cdc:billing:dev:1:1:{commit_lsn}:0")
    };
    headers.insert("Nats-Msg-Id", id);
    headers.insert("traceparent", TRACEPARENT);
    let ack = broker
        .publish_with_headers(
            format!("evt.acme.dev.billing.platform_fixture.counter.{op}"),
            headers,
            serde_json::to_vec(&event)?.into(),
        )
        .await?
        .await?;

    Ok(ack.sequence)
}

const NOTICE: &str = "notice text";

async fn publish_topic(
    broker: &jetstream::Context,
    message: &[(&str, &str)],
) -> anyhow::Result<u64> {
    let mut headers = async_nats::HeaderMap::new();
    for (name, value) in message {
        headers.insert(*name, *value);
    }
    let ack = broker
        .publish_with_headers(
            "topic.acme.dev.billing.first.platform_fixture.notice.done",
            headers,
            NOTICE.into(),
        )
        .await?
        .await?;
    Ok(ack.sequence)
}

fn trace_id(traceparent: &str) -> TraceId {
    let headers = HashMap::from([("traceparent".to_owned(), traceparent.to_owned())]);
    TraceContextPropagator::new()
        .extract(&headers)
        .span()
        .span_context()
        .trace_id()
}

/// Read the host's transaction messages since the last read.
async fn transaction_messages(
    admin: &mut sqlx::PgConnection,
) -> anyhow::Result<Vec<wamn_event::TransactionMessage>> {
    let messages: Vec<String> = sqlx::query_scalar(
        "SELECT split_part(data,'content:',2)
        FROM pg_logical_slot_get_changes('metadata',NULL,NULL)
        WHERE starts_with(data,'message: transactional: 1 prefix: ' || $1 || ',')",
    )
    .bind(wamn_event::TRANSACTION_MESSAGE)
    .fetch_all(admin)
    .await?;
    messages
        .iter()
        .map(|body| Ok(serde_json::from_str(body)?))
        .collect()
}

pub(super) async fn settled(consumer: &PullConsumer, sequence: u64) -> anyhow::Result<u64> {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut poll = tokio::time::interval(Duration::from_millis(10));
        loop {
            poll.tick().await;
            let info = consumer.get_info().await?;
            if info.ack_floor.stream_sequence == sequence
                && info.num_pending == 0
                && info.num_ack_pending == 0
            {
                assert_eq!(info.num_redelivered, 0);
                return Ok(info.delivered.consumer_sequence);
            }
        }
    })
    .await
    .context("waiting for handler settlement")?
}

async fn rows(observer: &mut sqlx::PgConnection) -> anyhow::Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM inventory.counter_event")
            .fetch_one(observer)
            .await?,
    )
}

/// Remove a fault before the host can retry. The host runs on the thread of the
/// test, so this call blocks that thread until another thread commits `statement`.
fn remove_fault(db: &database::Project, statement: &str) -> anyhow::Result<()> {
    std::thread::scope(|scope| {
        let removal = scope.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(async { database::execute(&mut db.admin().await?, statement).await })
        });
        removal
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm, env:WAMN_WORKFLOW_SERVICE_COMPONENT, env:WAMN_INGRESS_COMPONENT, env:WAMN_ROLLBACK_FIXTURE_SOURCE"]
async fn handler_delivery() -> anyhow::Result<()> {
    use tracing_subscriber::layer::SubscriberExt as _;
    let (send, mut logs) = tokio::sync::mpsc::unbounded_channel();
    // With one dispatcher, tracing-core caches the first caller's thread-local
    // interest. Keep a second dispatcher alive so delivery tests on other
    // threads cannot disable these events for this subscriber.
    let _other = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
    let tracer = opentelemetry_sdk::trace::SdkTracerProvider::builder()
        .build()
        .tracer("handler-test");
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::registry()
            .with(Attempts(send))
            .with(tracing_opentelemetry::layer().with_tracer(tracer)),
    );
    let source = input("WAMN_ROLLBACK_FIXTURE_SOURCE")?;
    let Fixture { app, request } = fixture("first", std::slice::from_ref(&source), None)?;
    let (db, mut admin) = project().await?;
    let mut observer = database::observer(&db.postgres, &db.database).await?;
    let user = identity::platform_principal_id(&mut admin, WORKFLOW_USER_NAME).await?;
    sqlx::query("SELECT pg_create_logical_replication_slot('metadata','test_decoding',true)")
        .execute(&mut admin)
        .await?;

    let (server, broker) = nats().await?;
    let name = wamn_registry::name::stream_name(&app.org, &app.project, &app.env);
    let target = wamn_registry::Triple::new(app.org.clone(), app.env.clone(), app.project.clone());
    let stream = broker
        .create_stream(jetstream::stream::Config {
            duplicate_window: Duration::from_millis(100),
            ..wamn_broker::events::source_stream_config(&target, std::num::NonZeroU32::MIN, None)
        })
        .await?;
    let topics = wamn_registry::name::topic_stream_name(&app.org, &app.project, &app.env);
    broker
        .create_stream(jetstream::stream::Config {
            duplicate_window: Duration::from_millis(100),
            ..wamn_broker::events::topic_stream_config(&target, std::num::NonZeroU32::MIN, None)
        })
        .await?;
    let host = host(&db, server.url(), &broker, &app, user, HELD_BYTES).await?;
    let track = subscriptions(&app)
        .find(|sub| sub.handler.operation.as_str() == "events.track")
        .context("tracking subscription")?;
    let filter = wamn_event::filter_subject(&app.org, &app.project, &app.env, track.topic);
    super::Consumer {
        context: Arc::new(broker.clone()),
        stream: name.clone(),
        name: track.name.clone(),
    }
    .ensure_handler(&filter)
    .await?;
    let consumer: PullConsumer = broker.get_consumer_from_stream(&track.name, &name).await?;
    // Advance the delivery count without waiting through the retry delays.
    let last = publish(&broker, 1, "update", 0, "fail-handler").await?;
    assert_eq!(stream.get_info().await?.state.messages, 1);
    for _ in 1..32 {
        let message = consumer
            .batch()
            .expires(Duration::from_secs(3))
            .max_messages(1)
            .messages()
            .await?
            .next()
            .await
            .context("missing redelivery")?
            .map_err(anyhow::Error::from_boxed)?;
        message
            .ack_with(jetstream::AckKind::Nak(None))
            .await
            .map_err(anyhow::Error::from_boxed)?;
    }
    // Both workloads must pull the same durable even though their app names differ.
    let second = fixture("second", &[source], None)?.request;
    for request in [request, second] {
        host.start(request).await?;
    }
    assert_eq!(settled(&consumer, last).await?, 32);
    assert_eq!(rows(&mut observer).await?, 0);
    let (level, attempt, _) = logs.try_recv()?;
    assert_eq!(level, tracing::Level::ERROR);
    assert_eq!(attempt.count, 32);
    assert_eq!(attempt.node_error, "terminal");
    assert!(!attempt.reason.is_empty());
    assert!(logs.is_empty());

    wait_for_pulls(&broker, &name, &track.name, 2).await?;
    let observe = subscriptions(&app)
        .find(|sub| sub.handler.operation.as_str() == "events.observe")
        .context("observer subscription")?;
    let other: PullConsumer = broker
        .get_consumer_from_stream(&observe.name, &name)
        .await?;
    // Inserts also run the SQL-free observer. Only the tracker emits metadata.
    let first = publish(&broker, 2, "insert", 15, "ok").await?;
    assert_eq!(settled(&other, first).await?, 1);
    assert_eq!(settled(&consumer, first).await?, 33);
    tokio::time::timeout(Duration::from_secs(5), async {
        while stream.get_info().await?.state.messages != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        anyhow::Ok(())
    })
    .await??;
    assert_eq!(rows(&mut observer).await?, 1);
    let messages = transaction_messages(&mut admin).await?;
    let [metadata] = messages.as_slice() else {
        anyhow::bail!("expected one transaction message")
    };
    assert_eq!(metadata.user, Some(user));
    assert_eq!(metadata.depth, 16);
    assert_eq!(
        metadata.traceparent.as_deref().map(trace_id),
        Some(trace_id(TRACEPARENT))
    );
    let again = tokio::time::timeout(Duration::from_secs(3), async {
        let mut poll = tokio::time::interval(Duration::from_millis(100));
        loop {
            poll.tick().await;
            let sequence = publish(&broker, 2, "insert", 15, "ok").await?;
            if sequence > first {
                return anyhow::Ok(sequence);
            }
        }
    })
    .await??;
    assert_eq!(settled(&other, again).await?, 2);
    assert_eq!(settled(&consumer, again).await?, 34);
    assert_eq!(rows(&mut observer).await?, 1);

    for (n, depth, attempt) in [(3, 16, 35), (0, 0, 36)] {
        let sequence = publish(&broker, n, "update", depth, "ok").await?;
        assert_eq!(settled(&consumer, sequence).await?, attempt);
        assert_eq!(rows(&mut observer).await?, 1);
        assert_eq!(logs.try_recv()?.0, tracing::Level::ERROR);
        assert!(logs.is_empty());
    }

    // Refuse the write until the first rollback, then let the same message succeed.
    database::execute(
        &mut admin,
        "ALTER TABLE inventory.counter_event ADD CONSTRAINT unavailable CHECK (false) NOT VALID",
    )
    .await?;
    let retry = publish(&broker, 4, "update", 0, "ok").await?;
    let (level, attempt, failed) = tokio::time::timeout(Duration::from_secs(30), logs.recv())
        .await?
        .context("missing attempt")?;
    assert_eq!(level, tracing::Level::WARN);
    assert_eq!(attempt.node_error, "terminal");
    assert_eq!(rows(&mut observer).await?, 1);
    remove_fault(
        &db,
        "ALTER TABLE inventory.counter_event DROP CONSTRAINT unavailable",
    )?;
    assert_eq!(settled(&consumer, retry).await?, 38);
    assert!(failed.elapsed() >= Duration::from_millis(500));
    assert_eq!(rows(&mut observer).await?, 2);

    stream.delete_consumer(&track.name).await?;
    wait_for_pulls(&broker, &name, &track.name, 2).await?;
    let next = publish(&broker, 5, "update", 0, "ok").await?;
    assert_eq!(settled(&consumer, next).await?, 1);
    assert_eq!(rows(&mut observer).await?, 3);
    assert!(logs.is_empty());

    // Each fault fails one attempt. The next attempt succeeds without the fault.
    let (app_role, platform_role) = (
        WorkloadRoleFamily::App.acl_role(),
        WorkloadRoleFamily::Platform.acl_role(),
    );
    let principal = "EXECUTE ON FUNCTION wamn_authority.platform_principal(text)";
    let claim = "EXECUTE ON FUNCTION platform.claim_write_log(text, text, bytea)";
    let refuse = "ALTER TABLE inventory.counter_event ADD CONSTRAINT refuse";
    let accept = "ALTER TABLE inventory.counter_event DROP CONSTRAINT refuse";
    let unavailable = "database unavailable";
    let cases = [
        (
            format!("REVOKE {principal} FROM {platform_role}"),
            format!("GRANT {principal} TO {platform_role}"),
            unavailable,
            vec![("step", "read workflow principal"), ("sqlstate", "42501")],
        ),
        (
            format!("REVOKE SELECT ON platform.role FROM {platform_role}"),
            format!("GRANT SELECT ON platform.role TO {platform_role}"),
            unavailable,
            vec![("step", "read role"), ("sqlstate", "42501")],
        ),
        (
            format!("REVOKE {claim} FROM {app_role}"),
            format!("GRANT {claim} TO {app_role}"),
            unavailable,
            vec![("step", "begin and claim"), ("sqlstate", "42501")],
        ),
        (
            format!("REVOKE INSERT ON inventory.counter_event FROM {app_role}"),
            format!("GRANT INSERT ON inventory.counter_event TO {app_role}"),
            "handler returned an error",
            vec![
                ("node_error", "terminal"),
                ("step", "handler statement"),
                ("sqlstate", "42501"),
            ],
        ),
        // PostgreSQL puts the row value in the detail of this error.
        (
            format!(
                "CREATE TABLE inventory.known_message (message_id text PRIMARY KEY);
                 {refuse} FOREIGN KEY (message_id) REFERENCES inventory.known_message
                    DEFERRABLE INITIALLY DEFERRED NOT VALID"
            ),
            accept.into(),
            "commit rolled back",
            vec![("step", "commit"), ("sqlstate", "23503")],
        ),
        // The signal ends the backend after the division fails, so the
        // connection reaches the rollback but cannot run it.
        (
            format!(
                "{refuse} CHECK (1 / (NOT pg_terminate_backend(pg_backend_pid()))::integer > 0)
                    NOT VALID"
            ),
            accept.into(),
            "handler returned an error",
            vec![
                ("node_error", "terminal"),
                ("step", "handler statement"),
                ("sqlstate", "22012"),
                ("rollback_sqlstate", "57P01"),
            ],
        ),
        // The sleep lets PostgreSQL act on the signal inside the statement, so
        // the connection is lost before the rollback.
        (
            format!(
                "{refuse} CHECK (pg_terminate_backend(pg_backend_pid()) AND pg_sleep(5) IS NULL)
                    NOT VALID"
            ),
            accept.into(),
            "handler returned an error",
            vec![
                ("node_error", "terminal"),
                ("step", "handler statement"),
                ("sqlstate", "57P01"),
                ("rollback_error_type", "connection lost"),
            ],
        ),
    ];
    let label = "private label";
    for ((lsn, stored), (fail, restore, reason, expected)) in (6..).zip(4..).zip(cases) {
        database::execute(&mut admin, &fail).await?;
        let sequence = publish(&broker, lsn, "update", 0, label).await?;
        let (level, attempt, _) = tokio::time::timeout(Duration::from_secs(30), logs.recv())
            .await?
            .context("missing attempt")?;
        remove_fault(&db, &restore)?;
        settled(&consumer, sequence).await?;
        assert_eq!(rows(&mut observer).await?, stored, "{fail}");
        assert!(logs.is_empty(), "{fail}: expected one log");
        assert_eq!(level, tracing::Level::WARN, "{fail}");
        assert_eq!(attempt.reason, reason, "{fail}");
        assert_eq!(attempt.cause(), expected.into_iter().collect(), "{fail}");
        for value in [label, "cdc:billing"] {
            assert!(!attempt.contains(value), "{fail}: {attempt:?}");
        }
    }

    let notice = subscriptions(&app)
        .find(|sub| matches!(sub.topic.source, EventSource::Topic(_)))
        .context("notice subscription")?;
    wait_for_pulls(&broker, &topics, &notice.name, 2).await?;
    let consumer: PullConsumer = broker
        .get_consumer_from_stream(&notice.name, &topics)
        .await?;
    transaction_messages(&mut admin).await?;
    let headers = [
        ("Nats-Msg-Id", "notice-1"),
        ("wamn-depth", "15"),
        ("traceparent", TRACEPARENT),
    ];
    let first = publish_topic(&broker, &headers).await?;
    assert_eq!(settled(&consumer, first).await?, 1);
    let messages: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT message_id, app, topic FROM inventory.topic_message WHERE body = $1",
    )
    .bind(NOTICE)
    .fetch_all(&mut observer)
    .await?;
    assert_eq!(
        messages,
        [(
            "notice-1".into(),
            "first".into(),
            "platform_fixture.notice.done".into()
        )]
    );
    let messages = transaction_messages(&mut admin).await?;
    let [metadata] = messages.as_slice() else {
        anyhow::bail!("expected one transaction message")
    };
    assert_eq!(metadata.depth, 16);
    assert_eq!(
        metadata.traceparent.as_deref().map(trace_id),
        Some(trace_id(TRACEPARENT))
    );

    let again = tokio::time::timeout(Duration::from_secs(3), async {
        let mut poll = tokio::time::interval(Duration::from_millis(100));
        loop {
            poll.tick().await;
            let sequence = publish_topic(&broker, &headers).await?;
            if sequence > first {
                return anyhow::Ok(sequence);
            }
        }
    })
    .await??;
    assert_eq!(settled(&consumer, again).await?, 2);
    assert!(logs.is_empty());

    for (headers, attempt) in [
        (&[("Nats-Msg-Id", "notice-2"), ("wamn-depth", "16")][..], 3),
        (&[("Nats-Msg-Id", "notice-3")], 4),
    ] {
        let sequence = publish_topic(&broker, headers).await?;
        assert_eq!(settled(&consumer, sequence).await?, attempt);
        assert_eq!(logs.try_recv()?.0, tracing::Level::ERROR);
        assert!(logs.is_empty());
    }
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM inventory.topic_message")
        .fetch_one(&mut observer)
        .await?;
    assert_eq!(stored, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm, env:WAMN_WORKFLOW_SERVICE_COMPONENT, env:WAMN_INGRESS_COMPONENT, env:WAMN_ROLLBACK_FIXTURE_SOURCE"]
async fn handler_commits_base_command_once() -> anyhow::Result<()> {
    let base = input("WAMN_ROLLBACK_FIXTURE_SOURCE")?;
    let overlay = base.with_file_name("platform_fixture_overlay");
    let Fixture { app, request } = fixture("first", &[base, overlay], None)?;
    let (db, mut admin) = project().await?;
    let mut observer = database::observer(&db.postgres, &db.database).await?;
    let user = identity::platform_principal_id(&mut admin, WORKFLOW_USER_NAME).await?;
    // The handler refuses the first insert after the base returns. PostgreSQL
    // refuses the second at commit. Only the third may send its queued message.
    database::execute(
        &mut admin,
        "CREATE TABLE inventory.allowed_event (id bigint PRIMARY KEY);
         INSERT INTO inventory.allowed_event VALUES (1), (3);
         ALTER TABLE inventory.counter_event ADD CONSTRAINT allowed
            FOREIGN KEY (id) REFERENCES inventory.allowed_event DEFERRABLE INITIALLY DEFERRED",
    )
    .await?;
    let (server, broker) = nats().await?;
    let target = wamn_registry::Triple::new(app.org.clone(), app.env.clone(), app.project.clone());
    broker
        .create_stream(wamn_broker::events::source_stream_config(
            &target,
            std::num::NonZeroU32::MIN,
            None,
        ))
        .await?;
    let mut stream = broker
        .create_stream(jetstream::stream::Config {
            duplicate_window: Duration::from_millis(100),
            ..wamn_broker::events::topic_stream_config(&target, std::num::NonZeroU32::MIN, None)
        })
        .await?;
    let topics = stream.cached_info().config.name.clone();
    let host = host(&db, server.url(), &broker, &app, user, HELD_BYTES).await?;
    host.start(request).await?;
    let subscription = |name: &str| {
        subscriptions(&app)
            .find(|sub| {
                sub.handler.operation.as_str() == name
                    && sub.topic.package.as_str() == "platform_fixture"
            })
            .context("missing topic subscription")
    };
    let forward = subscription("notice.forward")?;
    let receive = subscription("events.receive")?;
    wait_for_pulls(&broker, &topics, &forward.name, 1).await?;
    wait_for_pulls(&broker, &topics, &receive.name, 1).await?;
    let incoming: PullConsumer = broker
        .get_consumer_from_stream(&forward.name, &topics)
        .await?;
    let outgoing: PullConsumer = broker
        .get_consumer_from_stream(&receive.name, &topics)
        .await?;
    let id = uuid::Uuid::new_v4().to_string();
    let send = async || {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert("Nats-Msg-Id", id.as_str());
        headers.insert("wamn-depth", "0");
        let ack = broker
            .publish_with_headers(
                "topic.acme.dev.billing.first.platform_fixture.request.record",
                headers,
                NOTICE.into(),
            )
            .await?
            .await?;
        anyhow::Ok(ack.sequence)
    };
    let first = send().await?;
    assert_eq!(settled(&incoming, first).await?, 3);
    settled(&outgoing, first + 1).await?;
    let duplicate = send().await?;
    assert_eq!(duplicate, first + 2);
    assert_eq!(settled(&incoming, duplicate).await?, 4);
    assert_eq!(stream.info().await?.state.last_sequence, duplicate);
    let stored: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, message_id FROM inventory.counter_event")
            .fetch_all(&mut observer)
            .await?;
    assert_eq!(stored, [(3, id)]);
    let published: Vec<(String, String)> =
        sqlx::query_as("SELECT topic, body FROM inventory.topic_message")
            .fetch_all(&mut observer)
            .await?;
    assert_eq!(
        published,
        [("platform_fixture.notice.forwarded".into(), NOTICE.into())]
    );
    Ok(())
}
