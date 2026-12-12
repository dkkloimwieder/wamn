use super::*;
use crate::capture::Throttle;
use wamn_authentication::authorization::Authorization;
use wamn_identity_protocol::{AuthorityClass, workload_role::WorkloadRoleFamily};
use wamn_postgres::{
    ClassCredentials, CredentialProvider, ProjectConfig, ResolvedCredential, WamnPostgres,
};
use wamn_registry::{ProjectEnvKey, ProjectId, Triple};
use wamn_test_infrastructure::database;

fn throttled(
    store: WamnPostgres,
    target: Triple,
    operation: CanonicalName,
    policy: AppOperation,
) -> anyhow::Result<Arc<OperationHost>> {
    let store = Arc::new(store);
    let authorization = Arc::new(Authorization::new(Arc::clone(&store)));
    let mut host = OperationHost::new(store, authorization, 4096, Arc::default());
    host.capture = Throttle::stale(target.project.clone());
    let route = serde_json::json!([{
        "attachment_id": "fixture", "path": "/", "method": "POST",
        "body_limit": 4096, "sealed_operation_id": operation.as_str(),
        "operation_deadline_ms": 1000, "auth_policy": {"modes":["session"]}
    }]);
    let app = Arc::new(AppConfig {
        org: target.org,
        project: target.project,
        env: target.env,
        app: "fixture".parse()?,
        grant_cache_seconds: 60,
        connections: Vec::new(),
        components: vec![AppComponent {
            name: "fixture".into(),
            package: "fixture".parse()?,
            digest: wamn_digest::bytes_sha256(b"fixture"),
            connections: Vec::new(),
            schema: None,
            written_join_order: false,
            operations: [(operation, policy)].into(),
        }],
    });
    host.bind_entry_instance("workload", "fixture", Arc::clone(&app))?;
    let routes = wamn_engine::app::WorkloadRoutes::read(
        &[(wamn_routes::HTTP_ROUTES_CONFIG.into(), route.to_string())].into(),
        app,
    )?;
    host.scopes.bind_routes("fixture", Arc::new(routes));
    Ok(Arc::new(host))
}

fn policy(type_: AppOperationType, host_transaction: bool) -> AppOperation {
    AppOperation {
        component: "fixture".into(),
        public: false,
        host_transaction,
        type_: Some(type_),
        idempotency_key: None,
        envelope_maximum: None,
        signed_result: None,
    }
}

struct NoCheckout;

#[async_trait::async_trait]
impl CredentialProvider for NoCheckout {
    async fn resolve(
        &self,
        _: &ProjectId,
        _: AuthorityClass,
        _: Option<&ProjectEnvKey>,
    ) -> anyhow::Result<Option<ResolvedCredential>> {
        panic!("a refused write tried to acquire a database connection")
    }
}

fn bind_route(host: &Arc<OperationHost>) -> anyhow::Result<WamnOperation> {
    let invoker = WamnOperation::new(Arc::clone(host) as _, Arc::clone(&host.scopes));
    invoker.bind(
        "fixture",
        "workload",
        Arc::clone(&host.sibling_workload("fixture")?.app),
    );
    Ok(invoker)
}

#[tokio::test]
async fn admitted_read_keeps_its_binding_across_unbind() -> anyhow::Result<()> {
    use wash_runtime::plugin::{HostPlugin, WitInterfaces};

    let operation: CanonicalName = "fixture:order/get@1.0.0".parse()?;
    let host = throttled(
        WamnPostgres::with_provider(Arc::new(NoCheckout)),
        Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?),
        operation.clone(),
        policy(AppOperationType::Read, true),
    )?;
    let invoker = bind_route(&host)?;
    let route = Arc::from("fixture");
    let original = Arc::downgrade(&invoker.binding(&route).unwrap());
    let store = StoreOperation::new(&invoker, &route).unwrap();
    let (read, _) = authorize_entry(&host, &store.workload, None, &operation, false).unwrap();
    *store.open.lock().await = Some(read);

    invoker
        .on_workload_unbind(
            "workload",
            WitInterfaces::new(&std::collections::HashSet::new()),
        )
        .await?;
    assert!(original.upgrade().is_some());
    assert!(invoker.binding(&route).is_none());
    drop(store);
    assert!(original.upgrade().is_none());
    Ok(())
}

#[tokio::test]
async fn request_refuses_before_claim_or_begin() -> anyhow::Result<()> {
    let operation: CanonicalName = "fixture:order/create@1.0.0".parse()?;
    for host_transaction in [true, false] {
        let target = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
        let project = target.project.clone();
        let host = throttled(
            WamnPostgres::with_provider(Arc::new(NoCheckout)),
            target,
            operation.clone(),
            policy(AppOperationType::Write, host_transaction),
        )?;
        let invoker = bind_route(&host)?;
        let binding = invoker.binding("fixture").unwrap();
        let result = invoke_http_write(
            &host,
            "fixture",
            None,
            &operation,
            &binding,
            HttpWrite {
                context: NodeContext {
                    graph_id: String::new(),
                    graph_version: 0,
                    node_id: String::new(),
                    delivery_id: String::new(),
                    input_port: None,
                    occurrence: 0,
                    traceparent: None,
                    tracestate: None,
                    deadline_ms: None,
                    config: "{}".into(),
                },
                input: r#"[{"request_id":"create"}]"#.into(),
                deadline: tokio::time::Instant::now() + wamn_app::MAX_HOST_CALL_DURATION,
            },
        )
        .await;
        let Ok(Err(NodeError::RateLimited(detail))) = result else {
            panic!("expected a retry")
        };
        assert_eq!(detail.detail.code.as_deref(), Some("retry"));
        assert_eq!(detail.retry_after_ms, host.capture_retry_ms(&project));
    }
    Ok(())
}

// The private test server listens on a local port.
struct LocalProject(ProjectConfig);

#[async_trait::async_trait]
impl CredentialProvider for LocalProject {
    async fn resolve(
        &self,
        _: &ProjectId,
        class: AuthorityClass,
        _: Option<&ProjectEnvKey>,
    ) -> anyhow::Result<Option<ResolvedCredential>> {
        Ok(self.0.select(class))
    }
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn reads_pass_during_throttling() -> anyhow::Result<()> {
    let db = database::project().await?;
    let project_env = wamn_registry::name::project_database_key(&db.database).unwrap();
    let triple = project_env.triple();
    let project = triple.project.clone();
    let operation: CanonicalName = "fixture:order/get@1.0.0".parse()?;
    let credentials = ClassCredentials::default()
        .with_class(
            AuthorityClass::GuestSql,
            db.login_url(WorkloadRoleFamily::App.login_name())?,
        )
        .with_class(
            AuthorityClass::Platform,
            db.login_url(WorkloadRoleFamily::Platform.login_name())?,
        );
    let host = throttled(
        WamnPostgres::with_provider(Arc::new(LocalProject(ProjectConfig {
            credentials,
            guest_pool_max_size: 1,
            platform_pool_max_size: 1,
            wait_timeout_ms: 5000,
            statement_timeout_ms: 5000,
        }))),
        triple,
        operation.clone(),
        policy(AppOperationType::Read, true),
    )?;
    assert!(host.capture_retry_ms(&project).is_some());
    let principal = wamn_test_infrastructure::identity::platform_principal_id(
        &mut db.admin().await?,
        "wamn:provisioning",
    )
    .await?;
    let caller = AuthenticatedCaller::new(
        "fixture".parse()?,
        principal,
        wamn_app::ingress::CredentialType::Session,
        true,
        std::collections::HashSet::new(),
        None,
    );
    let mut read = authorize_http_read(&host, "fixture", Some(&caller), &operation)
        .await
        .unwrap();
    let transaction = read
        .transaction()
        .expect("authorized read has a transaction");
    transaction
        .commit(host.scopes.execution(read.scope()))
        .await?;
    read.settled = true;
    Ok(())
}
