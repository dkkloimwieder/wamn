use super::*;
use wamn_app::app_config::{AppComponent, AppConfig, AppConnection};
use wamn_postgres::{StaticCredentialProvider, WamnPostgres};
use wash_runtime::{
    host::{
        HostRef,
        http::{HostHandler, NullServer},
    },
    observability::{MeterKind, Meters},
    plugin::PluginBindings,
    types::{Component, Workload},
};

// The single call writes its result at offset 0 and its error string at offset 16.
const SIBLING: &str = r#"(component
    (import "wamn:integration/bound@0.1.0" (instance $bound
        (export "begin" (func (result (result (error string)))))))
    (core module $storage
        (memory (export "memory") 1)
        (func (export "realloc") (param i32 i32 i32 i32) (result i32) i32.const 16))
    (core instance $data (instantiate $storage))
    (core func $begin (canon lower (func $bound "begin")
        (memory $data "memory") (realloc (func $data "realloc"))))
    (core module $caller
        (import "" "begin" (func $begin (param i32)))
        (func (export "run") (result i32)
            i32.const 0 call $begin i32.const 0))
    (core instance $guest (instantiate $caller (with "" (instance (export "begin" (func $begin))))))
    (func (export "run") (result (result (error string)))
        (canon lift (core func $guest "run") (memory $data "memory"))))"#;

#[tokio::test]
async fn resolved_sibling_returns_begin_result() -> anyhow::Result<()> {
    let id = uuid::Uuid::new_v4().to_string();
    let mut sibling = Component {
        name: "device".into(),
        bytes: wat::parse_str(SIBLING)?.into(),
        ..Default::default()
    };
    sibling
        .local_resources
        .config
        .insert(INTEGRATION_CONFIG.into(), id.clone());
    let name: wamn_package::canonical_name::CanonicalName = "device".parse()?;
    let app = Arc::new(AppConfig {
        org: "acme".parse()?,
        project: "shop".parse()?,
        env: "dev".parse()?,
        app: "probe".parse()?,
        grant_cache_seconds: 0,
        screen_topics: std::collections::BTreeMap::new(),
        connections: vec![],
        components: vec![AppComponent {
            name: "probe".into(),
            package: "probe".parse()?,
            base_packages: std::collections::BTreeSet::new(),
            digest: wamn_digest::bytes_sha256(b"probe"),
            schema: None,
            edge_connections: false,
            written_join_order: false,
            operations: std::collections::BTreeMap::new(),
            connections: vec![AppConnection {
                selector: name.clone().into(),
                name,
                connection_id: id,
                mode: wamn_package::ConnectionMode::Read,
                interface: "wamn:modbus/read@1.0.0".into(),
                integration_type: "modbus".parse()?,
                runtime_type: wamn_connection_type::RuntimeType::Wasm,
                target_type: "local".into(),
            }],
        }],
    });
    let pools = WamnPostgres::with_provider(Arc::new(StaticCredentialProvider::default()));
    let cache = Arc::new(Authorization::new(Arc::new(pools)));
    cache.bind_app("probe", &app)?;
    let plugin: Arc<dyn HostPlugin> = Arc::new(IntegrationBound::new(cache));
    let plugins = HashMap::from([(plugin.id(), plugin)]);
    let handler: Arc<dyn HostHandler> = Arc::new(NullServer::default());
    let workload = wamn_engine::engine::build_engine(&[])?
        .initialize_workload(
            "probe",
            Workload {
                name: "probe".into(),
                namespace: "test".into(),
                owner: None,
                plugin_secrets: vec![],
                annotations: HashMap::new(),
                service: None,
                components: vec![sibling],
                host_interfaces: vec![WitInterface::from(BOUND)],
                volumes: vec![],
            },
        )
        .await?
        .resolve(
            Some(&plugins),
            &PluginBindings::new(),
            &HostRef::from_handler(&handler),
            &Meters::new(MeterKind::Off),
        )
        .await?;
    let component = workload
        .components()
        .read()
        .await
        .keys()
        .next()
        .context("integration sibling")?
        .to_owned();
    let mut store = workload.new_store(&component).await?;
    store.set_epoch_deadline(u64::MAX / 2);
    let instance = workload
        .instantiate_pre(&component)
        .await?
        .instantiate_async(&mut store)
        .await
        .expect("instantiate sibling");
    let run = instance
        .get_typed_func::<(), (Result<(), String>,)>(&mut store, "run")
        .expect("sibling exports run");
    let (result,) = run
        .call_async(&mut store, ())
        .await
        .expect("begin returns without trapping");
    assert_eq!(result, Err("connection unavailable".into()));
    Ok(())
}
