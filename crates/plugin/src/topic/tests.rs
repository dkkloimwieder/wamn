use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_nats::jetstream;
use serde_json::json;
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use wamn_app::app_config::{AppComponent, AppConfig, AppOperation, AppOperationType};
use wamn_authentication::authorization::Authorization;
use wamn_broker::nats::NativeConnection;
use wamn_connection::connection::ConnectionInvocation;
use wamn_connection::invocation::Scope;
use wamn_engine::invocation_scope::ScopeLifetime;
use wamn_engine::operation::ActiveScope;
use wamn_postgres::{StaticCredentialProvider, WamnPostgres};
use wamn_test_infrastructure::containers;
use wash_runtime::plugin::HostPlugin;
use wash_runtime::types::{Component, Workload};
use wash_runtime::wit::WitInterface;

use super::*;
use crate::{HELD_BYTES, TopicSender};

const DIRECT: &str = "orders:order/send@1.0.0";
const TRANSACTED: &str = "orders:order/record@1.0.0";

fn host(connection: NativeConnection) -> OperationHost {
    let provider = StaticCredentialProvider::default();
    host_with(
        Arc::new(WamnPostgres::with_provider(Arc::new(provider))),
        connection,
    )
}

fn host_with(pools: Arc<WamnPostgres>, connection: NativeConnection) -> OperationHost {
    let authorization = Arc::new(Authorization::new(Arc::clone(&pools)));
    OperationHost::new(pools, authorization, 4096, Arc::default())
        .with_topic_sender(Arc::new(TopicSender::new(Arc::new(connection), HELD_BYTES)))
}

fn unconnected() -> NativeConnection {
    NativeConnection {
        server: "nats://127.0.0.1:1".into(),
        context: tokio::sync::OnceCell::new(),
    }
}

/// The package `orders`, which has the base package `base`.
fn app() -> AppConfig {
    let operations = [(DIRECT, false), (TRANSACTED, true)].map(|(name, host_transaction)| {
        let policy = AppOperation {
            handler: None,
            component: "orders".into(),
            public: false,
            read_models: None,
            host_transaction,
            type_: None,
            idempotency_key: None,
            envelope_maximum: None,
            signed_result: None,
        };
        (name.parse().unwrap(), policy)
    });
    AppConfig {
        org: "acme".parse().unwrap(),
        project: "shop".parse().unwrap(),
        env: "dev".parse().unwrap(),
        app: "sales".parse().unwrap(),
        grant_cache_seconds: 0,
        screen_topics: std::collections::BTreeMap::new(),
        connections: vec![],
        components: vec![AppComponent {
            name: "orders".into(),
            package: "orders".parse().unwrap(),
            base_packages: ["base".parse().unwrap()].into(),
            digest: wamn_digest::bytes_sha256(b"orders"),
            connections: vec![],
            schema: None,
            edge_connections: false,
            written_join_order: false,
            operations: operations.into(),
        }],
    }
}

/// Enter one operation of the package `orders`.
fn enter(host: &OperationHost, operation: &str, read: bool) -> ScopeLifetime {
    let app = app();
    let invocation =
        ConnectionInvocation::for_operation(&app, &operation.parse().unwrap()).unwrap();
    host.scopes
        .enter(
            "call".into(),
            [
                Box::new(Authority {
                    app: Some(Arc::new(app)),
                    read,
                    ..Authority::default()
                }) as Box<dyn std::any::Any + Send + Sync>,
                Box::new(Scope {
                    principal: None,
                    context: None,
                    invocation: Some(invocation),
                }),
            ],
            wamn_engine::invocation_trace::InvocationTrace::capture(),
        )
        .unwrap()
}

#[tokio::test]
async fn publish_checks_the_operation_then_the_topic_then_the_size() {
    let host = host(unconnected());
    let publish = |topic, size| host.publish_topic("call", topic, "b".repeat(size));
    let (within, over) = (MAX_BODY_BYTES, MAX_BODY_BYTES + 1);
    assert_eq!(within, 1_000_000);

    assert!(matches!(
        publish("other.done", over).await,
        Err(PublishError::Unavailable)
    ));
    let scope = enter(&host, DIRECT, true);
    assert!(matches!(
        publish("other.done", over).await,
        Err(PublishError::ReadOperation)
    ));
    drop(scope);
    let _scope = enter(&host, DIRECT, false);
    for topic in ["other.done", "orders.*", "orders.wamn.x", "orders"] {
        assert!(
            matches!(
                publish(topic, over).await,
                Err(PublishError::InvalidTopic(_))
            ),
            "{topic}"
        );
    }
    for topic in ["orders.done", "base.done"] {
        assert!(matches!(
            publish(topic, over).await,
            Err(PublishError::TooLarge)
        ));
        // The message passes the checks. The host has no connection.
        assert!(matches!(
            publish(topic, within).await,
            Err(PublishError::Unavailable)
        ));
    }
}

/// Keep the text of all spans and events at each level.
#[derive(Clone, Default)]
struct AllText(Arc<Mutex<String>>);

impl tracing::field::Visit for AllText {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        write!(self.0.lock().unwrap(), " {field}={value:?}").unwrap();
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for AllText {
    fn on_new_span(
        &self,
        span: &tracing::span::Attributes<'_>,
        _: &tracing::Id,
        _: Context<'_, S>,
    ) {
        self.0.lock().unwrap().push_str(span.metadata().name());
        span.record(&mut self.clone());
    }
    fn on_record(&self, _: &tracing::Id, values: &tracing::span::Record<'_>, _: Context<'_, S>) {
        values.record(&mut self.clone());
    }
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        event.record(&mut self.clone());
    }
}

const BODY: &str = "private-body";

// The call writes its result at offset 64 and its error string at offset 128.
fn publisher_component() -> anyhow::Result<Vec<u8>> {
    let topic = "orders.done";
    Ok(wat::parse_str(format!(
        r#"(component
        (import "wamn:topic/publisher@0.1.0" (instance $topic
            (type $error (variant (case "invalid-topic" string) (case "too-large")
                (case "read-operation") (case "unavailable")))
            (export "publish-error" (type $e (eq $error)))
            (export "publish" (func async (param "topic" string) (param "body" string)
                (result (result (error $e)))))))
        (core module $storage
            (memory (export "memory") 1)
            (data (i32.const 0) "{topic}{BODY}")
            (func (export "realloc") (param i32 i32 i32 i32) (result i32) i32.const 128))
        (core instance $data (instantiate $storage))
        (core func $publish (canon lower (func $topic "publish")
            (memory $data "memory") (realloc (func $data "realloc"))))
        (core module $caller
            (import "" "publish" (func $publish (param i32 i32 i32 i32 i32)))
            (func (export "run")
                (call $publish (i32.const 0) (i32.const {}) (i32.const {}) (i32.const {})
                    (i32.const 64))))
        (core instance $guest (instantiate $caller
            (with "" (instance (export "publish" (func $publish))))))
        (func (export "run") async (canon lift (core func $guest "run"))))"#,
        topic.len(),
        topic.len(),
        BODY.len(),
    ))?)
}

#[tokio::test]
async fn the_body_stays_out_of_spans_and_events() -> anyhow::Result<()> {
    use wash_runtime::engine::{Engine, WasmProposal};

    let host = Arc::new(host(unconnected()));
    let engine = Engine::builder()
        .with_pooling_allocator(false)
        .with_wasm_proposal(WasmProposal::ComponentModelAsync)
        .build()?;
    let plugin = Arc::clone(&host) as Arc<dyn HostPlugin>;
    let workload = Workload {
        owner: None,
        plugin_secrets: Vec::new(),
        name: "test".into(),
        namespace: "test".into(),
        annotations: HashMap::new(),
        service: None,
        volumes: vec![],
        host_interfaces: vec![WitInterface::from("wamn:topic/publisher@0.1.0")],
        components: vec![Component {
            name: "orders".into(),
            bytes: publisher_component()?.into(),
            ..Default::default()
        }],
    };
    let resolved = engine
        .initialize_workload("workload", workload)
        .await?
        .resolve(
            Some(&HashMap::from([(plugin.id(), plugin)])),
            &wash_runtime::plugin::PluginBindings::default(),
            &wash_runtime::host::HostRef::detached(),
            &wash_runtime::observability::Meters::default(),
        )
        .await?;
    let components = resolved.components();
    let components = components.read().await;
    let id = Arc::clone(components.keys().next().unwrap());
    drop(components);
    let mut store = resolved.new_store(&id).await?;
    let instance = resolved
        .instantiate_pre(&id)
        .await?
        .instantiate_async(&mut store)
        .await?;
    let run = instance.get_func(&mut store, "run").unwrap();

    let text = AllText::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(text.clone()));
    let _scope = enter(&host, DIRECT, false);
    store
        .run_concurrent(async move |accessor| {
            let _active = ActiveScope::enter(accessor, Arc::from("call"));
            run.call_concurrent(accessor, &[], &mut []).await
        })
        .await??;
    let text = text.0.lock().unwrap();
    assert!(text.contains("wamn.topic.name=orders.done"), "{text}");
    assert!(!text.contains(BODY), "{text}");
    Ok(())
}

/// Start NATS with a stream for the topics of the test project.
pub(crate) async fn nats(
    max_payload: usize,
) -> anyhow::Result<(containers::Nats, jetstream::Context)> {
    let rendered = containers::render_platform_with(
        json!({"nats":{"config":{
            "cluster":{"enabled":false}, "resolver":{"enabled":false},
            "merge":{"max_payload":max_payload}
        }}}),
        &[],
    )?;
    let server = containers::start_nats(&rendered, "").await?;
    let client = server.connect_options().connect(server.url()).await?;
    let context = jetstream::new(client);
    context
        .create_stream(jetstream::stream::Config {
            name: "TOPIC".into(),
            subjects: vec!["topic.acme.dev.shop.>".into()],
            duplicate_window: wamn_event::reader::CDC_DUPLICATE_WINDOW,
            ..Default::default()
        })
        .await?;
    Ok((server, context))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn an_operation_without_a_transaction_sends_at_once() -> anyhow::Result<()> {
    let (server, context) = nats(900_000).await?;
    let mut stream = context.get_stream("TOPIC").await?;
    let host = host(NativeConnection {
        server: server.url().into(),
        context: tokio::sync::OnceCell::from(Arc::new(context)),
    });
    let publish = |size| host.publish_topic("call", "base.done", "b".repeat(size));

    let scope = enter(&host, TRANSACTED, false);
    assert!(matches!(publish(1).await, Err(PublishError::Unavailable)));
    drop(scope);
    let _scope = enter(&host, DIRECT, false);
    assert!(matches!(
        publish(900_000).await,
        Err(PublishError::TooLarge)
    ));
    publish(1).await?;
    let info = stream.info().await?;
    assert_eq!(info.state.messages, 1);
    let stored = stream.get_raw_message(1).await?;
    assert_eq!(
        stored.subject.as_str(),
        "topic.acme.dev.shop.sales.base.done"
    );

    server.pause().await?;
    let started = Instant::now();
    assert!(matches!(publish(1).await, Err(PublishError::Unavailable)));
    let elapsed = started.elapsed();
    assert!(
        (ATTEMPT_LIMIT..ATTEMPT_LIMIT + Duration::from_secs(1)).contains(&elapsed),
        "{elapsed:?}"
    );
    server.unpause().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_failed_command_keeps_its_claim_only_after_an_unanswered_publish() -> anyhow::Result<()> {
    use wamn_app::ingress::{AuthenticatedCaller, CredentialType};
    use wamn_connection::connection::GraphPosition;
    use wamn_engine::operation::node_types::Emission;

    use crate::operation::WorkflowNode;

    let (database, nats) =
        tokio::try_join!(wamn_test_infrastructure::database::project(), nats(1 << 20))?;
    let (server, context) = nats;
    context
        .update_stream(jetstream::stream::Config {
            max_message_size: 1_000,
            ..context
                .get_stream("TOPIC")
                .await?
                .cached_info()
                .config
                .clone()
        })
        .await?;
    let pools = Arc::new(wamn_test_infrastructure::database::local_store(&database)?);
    let connected = NativeConnection {
        server: server.url().into(),
        context: tokio::sync::OnceCell::from(Arc::new(context)),
    };
    let operation = DIRECT.parse()?;
    let mut app = app();
    app.components[0]
        .operations
        .get_mut(&operation)
        .unwrap()
        .type_ = Some(AppOperationType::Write);
    let app = Arc::new(app);
    let [connected, unconnected] = [connected, unconnected()].map(|connection| {
        let host = Arc::new(host_with(Arc::clone(&pools), connection));
        host.bind_entry_instance("fixture", "orders", Arc::clone(&app))
            .map(|()| host)
    });
    let (connected, unconnected) = (connected?, unconnected?);
    let caller = AuthenticatedCaller::new(
        "orders".parse()?,
        uuid::Uuid::new_v4().into(),
        CredentialType::Session,
        false,
        std::collections::HashSet::new(),
        None,
    );
    // Publish once, give up after `patience`, and return an error for the item.
    let run = async |host: &Arc<OperationHost>, id: &str, size: usize, patience: Duration| {
        let node = WorkflowNode {
            route: "orders",
            sibling: "orders",
            operation: &operation,
            caller: caller.clone(),
            position: GraphPosition {
                graph_hash: wamn_digest::bytes_sha256(b"orders"),
                app: "sales".parse()?,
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
                json!([{"request_id": id}]).to_string(),
                Instant::now() + wamn_app::MAX_HOST_CALL_DURATION,
                |scope, _| {
                    let scope = scope.to_owned();
                    async move {
                        let publish = host.publish_topic(&scope, "orders.done", "b".repeat(size));
                        if let Ok(result) = tokio::time::timeout(patience, publish).await {
                            assert!(matches!(result, Err(PublishError::Unavailable)));
                        }
                        Ok(Ok(Emission {
                            port: None,
                            payload: json!([{"request_id": id, "error": {"code": "retry"}}])
                                .to_string(),
                        }))
                    }
                },
            )
            .await?
            .unwrap();
        let [answer]: [serde_json::Value; 1] = serde_json::from_str(&result.payload)?;
        anyhow::Ok(answer["error"]["code"].as_str().unwrap().to_owned())
    };

    // The second run shows whether the claim of the first one is still open.
    let full = ATTEMPT_LIMIT * 2;
    for _ in 0..2 {
        assert_eq!(run(&unconnected, "unconnected", 1, full).await?, "retry");
        assert_eq!(run(&connected, "refused", 2_000, full).await?, "retry");
    }
    server.pause().await?;
    for (id, patience) in [("unanswered", full), ("cancelled", Duration::from_secs(1))] {
        assert_eq!(run(&connected, id, 1, patience).await?, "outcome-unknown");
        assert_eq!(run(&connected, id, 1, patience).await?, "in-progress");
    }
    server.unpause().await?;
    Ok(())
}
