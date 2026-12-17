use super::*;
use wash_runtime::host::{HostApi, HostBuilder};
use wash_runtime::types::{
    Component, Workload, WorkloadStartRequest, WorkloadState, WorkloadStopRequest,
};

const GUEST: &str = r#"(component
    (import "wamn:operation/operation@0.1.0" (instance))
    (type $ctx (record
        (field "graph-id" string) (field "graph-version" u32)
        (field "node-id" string) (field "delivery-id" string)
        (field "input-port" (option string)) (field "occurrence" u32)
        (field "traceparent" (option string)) (field "tracestate" (option string))
        (field "deadline-ms" (option u64)) (field "config" string)))
    (export $context "context" (type $ctx))
    (core module $m
        (memory (export "memory") 1)
        (func (export "alloc") (param i32 i32 i32 i32) (result i32) i32.const 64)
        (func (export "run") (param i32) (result i32)
            i32.const 4 i32.const 42 i32.store i32.const 0))
    (core instance $i (instantiate $m))
    (func $run (param "context" $context) (param "input" string) (result (result u32))
        (canon lift (core func $i "run") (memory $i "memory") (realloc (func $i "alloc"))))
    (instance $api (export "run" (func $run)))
    (export "fixture:order/get@1.0.0" (instance $api)))"#;

#[tokio::test]
async fn admitted_read_dispatches_during_workload_stop() -> anyhow::Result<()> {
    let scopes = Arc::new(InvocationScopes::default());
    let operations = Arc::new(WamnOperation::new(
        Arc::clone(&scopes) as _,
        Arc::clone(&scopes),
    ));
    let host = HostBuilder::new()
        .with_engine(crate::engine::build_engine(&[])?)
        .with_plugin(Arc::clone(&operations) as Arc<dyn HostPlugin>)?
        .build()?
        .start()
        .await?;
    let mut component = Component {
        name: "fixture".into(),
        bytes: wat::parse_str(GUEST)?.into(),
        ..Component::default()
    };
    let app = serde_json::json!({
        "org":"acme", "project":"billing", "env":"dev", "app":"fixture",
        "grant-cache-seconds":60, "components":[{
            "name":"fixture", "package":"fixture", "digest":wamn_digest::bytes_sha256(&component.bytes),
            "connections":[], "operations":{"fixture:order/get@1.0.0":{
                "component":"fixture", "public":false, "host-transaction":true, "type":"read"
            }}
        }]
    });
    component
        .local_resources
        .config
        .insert(wamn_app::app_config::APP_CONFIG.into(), app.to_string());
    let started = host
        .workload_start(WorkloadStartRequest {
            workload_id: "old".into(),
            workload: Workload {
                name: "fixture".into(),
                namespace: "test".into(),
                owner: None,
                plugin_secrets: Vec::new(),
                annotations: HashMap::new(),
                service: None,
                components: vec![component],
                host_interfaces: vec![WitInterface::from("wamn:operation/operation@0.1.0")],
                volumes: Vec::new(),
            },
        })
        .await?;
    anyhow::ensure!(
        started.workload_status.workload_state == WorkloadState::Running,
        "{}",
        started.workload_status.message
    );
    let route = operations
        .bindings
        .read()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let binding = operations.binding(&route).unwrap();
    let scope = scopes.enter("read".into(), [], InvocationTrace::capture())?;
    let context = node_types::NodeContext {
        graph_id: String::new(),
        graph_version: 0,
        node_id: String::new(),
        delivery_id: String::new(),
        input_port: None,
        occurrence: 0,
        traceparent: None,
        tracestate: None,
        deadline_ms: None,
        config: String::new(),
    };
    // Poll stop first, at the point where SQL returns the admitted call.
    let stop = host.workload_stop(WorkloadStopRequest {
        workload_id: "old".into(),
    });
    let stop = operations.stop_after_requests("old", stop);
    let read = async move {
        binding
            .invoke(
                &scopes,
                Arc::from(scope.id()),
                "fixture:order/get@1.0.0".parse()?,
                context,
                "[]".into(),
            )
            .await
    };
    let (stopped, result) = tokio::join!(biased; stop, read);
    stopped?;
    assert_eq!(
        serde_json::from_str::<Vec<u32>>(&result?.unwrap().payload)?,
        [42]
    );
    host.stop().await
}
