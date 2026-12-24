//! Exercise the workflow service through its entry and pull consumer.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Notify, oneshot};
use tokio::time::timeout;
use wash_runtime::engine::ctx::SharedCtx;
use wash_runtime::engine::dispatch::{DispatchTarget, GuestCall, GuestCallFuture};
use wash_runtime::engine::workload::{ResolvedWorkload, WorkloadItem};
use wash_runtime::host::{HostApi, HostBuilder};
use wash_runtime::plugin::{
    HostPlugin, PluginBindingSet, PluginBindings, WitInterfaces,
    wasmcloud_nats::{PLUGIN_NATS_ID, WasmcloudNats},
};
use wash_runtime::types::{LocalResources, Service, Workload, WorkloadStartRequest, WorkloadState};
use wash_runtime::wasmtime::component::types::ComponentItem;
use wash_runtime::wasmtime::component::{Accessor, Instance, ResourceType};
use wash_runtime::wasmtime::format_err;
use wash_runtime::wit::{WitInterface, WitWorld};

mod bindings {
    wash_runtime::wasmtime::component::bindgen!({
        path: "../../wit/wamn-workflow",
        world: "service",
        imports: { default: async | trappable },
        exports: { default: async },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}

use bindings::exports::wamn::workflow::entry;
use bindings::wamn::workflow::run::{
    DataChange, DataChangeConsumer, HandlerConsumer, LeasedRun, Refusal, Rejection, Workflow,
};

const ID: &str = "wamn-workflow";
const RUN: &str = "wamn:workflow/run@0.1.0";
const DEADLINE: Duration = Duration::from_secs(60);

/// Supply workflow imports while the component runs.
#[derive(Default)]
struct Imports {
    waiting: Arc<Notify>,
    deliveries: Option<tokio::sync::mpsc::UnboundedSender<u64>>,
    target: Mutex<Option<DispatchTarget>>,
}

#[async_trait::async_trait]
impl HostPlugin for Imports {
    fn id(&self) -> &'static str {
        ID
    }

    fn world(&self) -> WitWorld {
        WitWorld {
            imports: HashSet::from([WitInterface::from("wamn:workflow/run,node@0.1.0")]),
            exports: HashSet::new(),
        }
    }

    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        _interfaces: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        let component = item.component().clone();
        let engine = component.engine();
        let linker = item.linker()?;
        // The host links WASI and, for delivery tests, JetStream.
        for (name, import) in component.component_type().imports(engine) {
            let ComponentItem::ComponentInstance(instance) = import.ty else {
                continue;
            };
            if name.starts_with("wasi:")
                || (self.deliveries.is_some()
                    && (name == "workflow" || name.starts_with("wasmcloud:nats/")))
            {
                continue;
            }
            let mut linker = linker.instance(name)?;
            for (export, item) in instance.exports(engine) {
                match item.ty {
                    ComponentItem::Resource(_) => {
                        linker.resource(export, ResourceType::host::<()>(), |_, _| Ok(()))?;
                    }
                    ComponentItem::ComponentFunc(_)
                        if name == RUN
                            && export == "data-change-consumers"
                            && self.deliveries.is_some() =>
                    {
                        linker.func_wrap_concurrent(export, |_, ()| {
                            Box::pin(async {
                                Ok((Ok::<_, Refusal>(vec![DataChangeConsumer {
                                    workflow_id: "orders".into(),
                                    stream: "EVENTS".into(),
                                    consumer: "orders".into(),
                                }]),))
                            })
                        })?;
                    }
                    ComponentItem::ComponentFunc(_)
                        if name == RUN
                            && export == "admit-data-change"
                            && self.deliveries.is_some() =>
                    {
                        let deliveries = self.deliveries.clone().unwrap();
                        linker.func_wrap_concurrent(
                            export,
                            move |_, (message,): (DataChange,)| {
                                let _ = deliveries.send(message.stream_sequence);
                                Box::pin(async move {
                                    let refusal = if message.stream_sequence == 1 {
                                        Rejection::End
                                    } else {
                                        Rejection::RetryAfterMs(500)
                                    };
                                    Ok((Err::<Option<LeasedRun>, _>(refusal),))
                                })
                            },
                        )?;
                    }
                    ComponentItem::ComponentFunc(_)
                        if name == RUN && matches!(export, "admit-schedules" | "take-expired") =>
                    {
                        linker.func_new_concurrent(export, |_, _, _, _| {
                            Box::pin(std::future::pending())
                        })?;
                    }
                    ComponentItem::ComponentFunc(_)
                        if name == RUN && export == "data-change-consumers" =>
                    {
                        let waiting = Arc::clone(&self.waiting);
                        linker.func_new_concurrent(export, move |_, _, _, _| {
                            waiting.notify_one();
                            Box::pin(std::future::pending())
                        })?;
                    }
                    ComponentItem::ComponentFunc(_)
                        if name == RUN && export == "handler-consumers" =>
                    {
                        linker.func_wrap_concurrent(export, |_, ()| {
                            Box::pin(async {
                                Ok((Ok::<Vec<HandlerConsumer>, Refusal>(Vec::new()),))
                            })
                        })?;
                    }
                    ComponentItem::ComponentFunc(func) if func.async_() => {
                        linker.func_new_concurrent(export, |_, _, _, _| {
                            Box::pin(async { Err(format_err!("the test serves no such import")) })
                        })?;
                    }
                    ComponentItem::ComponentFunc(_) => {
                        linker.func_new(export, |_, _, _, _| {
                            Err(format_err!("the test serves no such import"))
                        })?;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    async fn on_workload_resolved(
        &self,
        workload: &ResolvedWorkload,
        item: &str,
    ) -> anyhow::Result<()> {
        let target = workload.dispatch_target(item, ID).await?;
        *self.target.lock().expect("target lock") = Some(target);
        Ok(())
    }
}

struct Call {
    reply: oneshot::Sender<Result<entry::Response, Refusal>>,
}

impl GuestCall for Call {
    fn describe(&self) -> &'static str {
        "wamn:workflow/entry#call"
    }

    fn call(
        self: Box<Self>,
        accessor: &Accessor<SharedCtx>,
        instance: Instance,
    ) -> GuestCallFuture<'_> {
        Box::pin(async move {
            let service =
                accessor.with(|mut access| bindings::Service::new(&mut access, &instance))?;
            let input = entry::Request {
                handle: "request".to_owned(),
                run_id: None,
                definition: Workflow {
                    id: "workflow".to_owned(),
                    version: 1,
                    graph_json: "{}".to_owned(),
                },
                input_json: "{}".to_owned(),
                remaining_ms: 10_000,
            };
            let result = service
                .wamn_workflow_entry()
                .call_call(accessor, input)
                .await?;
            let _ = self.reply.send(result);
            Ok(None)
        })
    }
}

async fn start_service(
    imports: &Arc<Imports>,
    server: Option<&str>,
) -> Arc<wash_runtime::host::Host> {
    let path = std::env::var_os("WAMN_WORKFLOW_SERVICE_COMPONENT")
        .expect("set WAMN_WORKFLOW_SERVICE_COMPONENT to the built workflow service");
    let bytes = std::fs::read(&path).expect("read the workflow service component");
    let engine = wamn_engine::engine::build_engine(&[]).expect("production WAMN engine");
    let mut builder = HostBuilder::new()
        .with_engine(engine)
        .with_plugin(Arc::clone(imports) as Arc<dyn HostPlugin>)
        .expect("register the import plugin");
    let mut host_interfaces = vec![WitInterface::from("wamn:workflow/run,node@0.1.0")];
    if let Some(url) = server {
        let mut interface = WitInterface::from("wasmcloud:nats/jetstream@0.1.3");
        interface.name = Some("workflow".into());
        let config = [
            ("servers", url),
            ("stream-allow", "EVENTS"),
            ("subject-allow", "evt.>"),
        ]
        .into_iter()
        .collect();
        host_interfaces.push(interface);
        let bindings = PluginBindingSet::new(PLUGIN_NATS_ID).with_binding("workflow", config);
        builder = builder
            .with_plugin(Arc::new(WasmcloudNats::new()))
            .expect("register JetStream")
            .with_plugin_bindings(PluginBindings::new().with_plugin(bindings));
    }
    let host = builder
        .build()
        .expect("build the host")
        .start()
        .await
        .expect("start the host");
    let started = host
        .workload_start(WorkloadStartRequest {
            workload_id: "workflow".to_owned(),
            workload: Workload {
                namespace: "test".to_owned(),
                name: "workflow".to_owned(),
                owner: None,
                plugin_secrets: Vec::new(),
                annotations: HashMap::new(),
                service: Some(Service {
                    ports: Vec::new(),
                    bytes: bytes.into(),
                    digest: None,
                    local_resources: LocalResources::default(),
                    max_restarts: 0,
                }),
                components: Vec::new(),
                host_interfaces,
                volumes: Vec::new(),
            },
        })
        .await
        .expect("start the workflow service");
    assert_eq!(
        started.workload_status.workload_state,
        WorkloadState::Running,
        "{}",
        started.workload_status.message
    );
    host
}

#[tokio::test]
#[ignore = "requires: env:WAMN_WORKFLOW_SERVICE_COMPONENT"]
async fn entry_call_returns_while_cli_run_waits() {
    let imports = Arc::new(Imports::default());
    let _host = start_service(&imports, None).await;
    timeout(DEADLINE, imports.waiting.notified())
        .await
        .expect("cli/run reaches its first waiting import");
    let target = imports
        .target
        .lock()
        .expect("target lock")
        .clone()
        .expect("the service resolved a dispatch target");
    let (reply, answer) = oneshot::channel();
    timeout(DEADLINE, target.dispatch(Call { reply }))
        .await
        .expect("the entry call finishes within the deadline")
        .expect("the entry call returns instead of trapping");
    answer
        .await
        .expect("the entry call replies")
        .expect_err("an empty graph is refused");
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm, env:WAMN_WORKFLOW_SERVICE_COMPONENT"]
async fn refused_event_ends_delivery_while_storage_failure_retries() -> anyhow::Result<()> {
    use async_nats::jetstream::{self, consumer, stream};
    use wamn_test_infrastructure::containers;

    let rendered = containers::render_platform_with(
        serde_json::json!({"nats":{"config":{
            "cluster":{"enabled":false}, "resolver":{"enabled":false}, "nats":{"tls":{"enabled":false}}
        }}}),
        &[],
    )?;
    let server = containers::start_nats(&rendered, "").await?;
    let client = server
        .connect_options()
        .require_tls(false)
        .connect(server.url())
        .await?;
    let broker = jetstream::new(client);
    let stream = broker
        .create_stream(stream::Config {
            name: "EVENTS".into(),
            subjects: vec!["evt.>".into()],
            ..Default::default()
        })
        .await?;
    let consumer = stream
        .create_consumer(consumer::pull::Config {
            durable_name: Some("orders".into()),
            filter_subject: "evt.orders".into(),
            ack_wait: Duration::from_secs(2),
            max_ack_pending: 1,
            ..Default::default()
        })
        .await?;
    for body in ["old", "retry"] {
        broker.publish("evt.orders", body.into()).await?.await?;
    }
    let (send, mut deliveries) = tokio::sync::mpsc::unbounded_channel();
    let imports = Arc::new(Imports {
        deliveries: Some(send),
        ..Default::default()
    });
    let _host = start_service(&imports, Some(server.url())).await;
    for sequence in [1, 2, 2] {
        assert_eq!(timeout(DEADLINE, deliveries.recv()).await?, Some(sequence));
    }
    assert_eq!(consumer.get_info().await?.ack_floor.stream_sequence, 1);
    Ok(())
}
