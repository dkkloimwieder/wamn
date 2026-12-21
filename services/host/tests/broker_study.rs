use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Full};
use hyper::{
    HeaderMap, Method, Request, Uri,
    body::{Bytes, Incoming},
    header::{CONTENT_TYPE, HOST},
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use wash_runtime::{
    engine::workload::ResolvedWorkload,
    host::{
        HostApi, HostBuilder,
        allowed_hosts::AllowedHost,
        egress_credential::{EgressCaller, LeasedSource, SecretBytes},
        egress_policy::EgressAddressGate,
        http::{
            BrokeredCall, DefaultOutgoingHandler, DevRouter, Ingress, IngressRoute,
            OutgoingHandler, RequestIoFuture, RouteError, Router, SendFuture,
        },
        http_client::{CallerTlsPolicy, PooledClient, TlsSelection},
        workload_identity::WorkloadCredentials,
    },
    plugin::wasmcloud_broker::{
        BrokerCaller, BrokerOutcome, BrokerPolicy, BrokerUse, ClientBinding, Presenter,
        WasmcloudBroker,
    },
    types::{
        Component, Workload, WorkloadOwner, WorkloadStartRequest, WorkloadState,
        WorkloadStopRequest,
    },
    wit::WitInterface,
};
use wasmtime_wasi_http::{Error, RequestOptions, WasiBody};

#[derive(Default)]
struct Observations {
    router: Mutex<Vec<String>>,
    policy: Mutex<Vec<String>>,
    outgoing: Mutex<Vec<Arc<Mutex<Exchange>>>>,
}

struct Exchange {
    request: String,
    sent: Vec<u8>,
    response: Option<String>,
    received: Vec<u8>,
}

fn headers(fields: &HeaderMap) -> String {
    let names: Vec<_> = fields
        .keys()
        .map(hyper::header::HeaderName::as_str)
        .collect();
    format!(
        "headers={names:?} content-type={:?}",
        fields.get(CONTENT_TYPE)
    )
}

struct Outgoing {
    inner: DefaultOutgoingHandler,
    observations: Arc<Observations>,
}

impl Outgoing {
    fn record(
        &self,
        id: &str,
        request: Request<WasiBody>,
        dispatch: impl FnOnce(Request<WasiBody>) -> SendFuture,
    ) -> SendFuture {
        let exchange = Arc::new(Mutex::new(Exchange {
            request: format!(
                "{id} {} {} {}",
                request.method(),
                request.uri(),
                headers(request.headers())
            ),
            sent: Vec::new(),
            response: None,
            received: Vec::new(),
        }));
        self.observations
            .outgoing
            .lock()
            .unwrap()
            .push(Arc::clone(&exchange));
        let sent = Arc::clone(&exchange);
        let future = dispatch(request.map(|body| {
            body.map_frame(move |frame| {
                if let Some(data) = frame.data_ref() {
                    sent.lock().unwrap().sent.extend_from_slice(data);
                }
                frame
            })
            .boxed_unsync()
        }));
        Box::new(async move {
            let (response, io) = Box::into_pin(future).await?;
            exchange.lock().unwrap().response = Some(format!(
                "{} {}",
                response.status(),
                headers(response.headers())
            ));
            let response = response.map(|body| {
                body.map_frame(move |frame| {
                    if let Some(data) = frame.data_ref() {
                        exchange.lock().unwrap().received.extend_from_slice(data);
                    }
                    frame
                })
                .boxed_unsync()
            });
            Ok((response, io))
        })
    }
}

impl OutgoingHandler for Outgoing {
    fn send_request(
        &self,
        id: &str,
        request: Request<WasiBody>,
        options: Option<RequestOptions>,
        io: RequestIoFuture,
    ) -> SendFuture {
        self.record(id, request, |req| {
            self.inner.send_request(id, req, options, io)
        })
    }
    fn send_request_with(
        &self,
        id: &str,
        request: Request<WasiBody>,
        options: Option<RequestOptions>,
        io: RequestIoFuture,
        tls: TlsSelection,
    ) -> SendFuture {
        self.record(id, request, |req| {
            self.inner.send_request_with(id, req, options, io, tls)
        })
    }
    fn client_tls_config(&self) -> Option<Arc<rustls::ClientConfig>> {
        self.inner.client_tls_config()
    }
    fn set_caller_tls(&self, caller: &str, policy: Option<Arc<dyn CallerTlsPolicy>>) -> Result<()> {
        self.inner.set_caller_tls(caller, policy)
    }
    fn destination_tls(&self, caller: &str, uri: &Uri) -> TlsSelection {
        self.inner.destination_tls(caller, uri)
    }
    fn never_presents_client_identity(&self) -> bool {
        self.inner.never_presents_client_identity()
    }
    fn grpc_transport_carrying_secret_with(
        &self,
        id: &str,
        uri: &Uri,
        tls: TlsSelection,
    ) -> Result<Option<PooledClient>, Error> {
        self.inner.grpc_transport_carrying_secret_with(id, uri, tls)
    }
    fn grpc_transport_for(&self, id: &str, uri: &Uri) -> Result<Option<PooledClient>, Error> {
        self.inner.grpc_transport_for(id, uri)
    }
    fn grpc_transport_with(
        &self,
        id: &str,
        uri: &Uri,
        tls: TlsSelection,
    ) -> Result<Option<PooledClient>, Error> {
        self.inner.grpc_transport_with(id, uri, tls)
    }
    fn grpc_transport(&self, id: &str) -> Option<PooledClient> {
        self.inner.grpc_transport(id)
    }
    fn grpc_transport_carrying_secret(&self, id: &str) -> Option<PooledClient> {
        self.inner.grpc_transport_carrying_secret(id)
    }
    fn accepts_secrets(&self) -> bool {
        self.inner.accepts_secrets()
    }
    fn network_only(&self, id: &str, uri: &Uri) -> bool {
        self.inner.network_only(id, uri)
    }
    fn on_workload_bind(&self, id: &str, concurrency: usize) {
        self.inner.on_workload_bind(id, concurrency);
    }
    fn on_workload_unbind(&self, id: &str) {
        self.inner.on_workload_unbind(id);
    }
    fn install_egress_gate(&self, policy: EgressAddressGate) {
        self.inner.install_egress_gate(policy);
    }
    fn presents_workload_identity(&self) -> bool {
        self.inner.presents_workload_identity()
    }
    fn permits_delegated_transport(&self) -> bool {
        self.inner.permits_delegated_transport()
    }
    fn install_workload_credentials(&self, credentials: WorkloadCredentials) {
        self.inner.install_workload_credentials(credentials);
    }
}

struct StudyRouter {
    inner: DevRouter,
    observations: Arc<Observations>,
}

#[async_trait::async_trait]
impl Router for StudyRouter {
    async fn on_workload_resolved(
        &self,
        workload: &ResolvedWorkload,
        component: &str,
    ) -> Result<()> {
        self.inner.on_workload_resolved(workload, component).await
    }
    async fn on_workload_unbind(&self, id: &str) -> Result<()> {
        self.inner.on_workload_unbind(id).await
    }
    async fn on_service_http_resolved(&self, id: &str, routes: &[IngressRoute]) -> Result<()> {
        self.inner.on_service_http_resolved(id, routes).await
    }
    fn allow_outgoing_request(
        &self,
        id: &str,
        request: &Request<WasiBody>,
        options: Option<RequestOptions>,
        hosts: &[AllowedHost],
    ) -> Result<()> {
        self.inner
            .allow_outgoing_request(id, request, options, hosts)
    }
    fn allow_brokered_request(
        &self,
        caller: EgressCaller<'_>,
        call: BrokeredCall<'_>,
        request: &Request<WasiBody>,
    ) -> Result<()> {
        self.observations.router.lock().unwrap().push(format!(
            "{} {} {:?} {} {}",
            call.label(),
            call.audit_id(),
            caller.component_id(),
            request.method(),
            request.uri()
        ));
        Ok(())
    }
    fn route_incoming_request(&self, request: &Request<Incoming>) -> Result<String, RouteError> {
        self.inner.route_incoming_request(request)
    }
}

struct Policy {
    binding: Arc<ClientBinding>,
    observations: Arc<Observations>,
}

impl BrokerPolicy for Policy {
    fn client(&self, _: &BrokerCaller, label: &str) -> Option<Arc<ClientBinding>> {
        (label == "upstream").then(|| Arc::clone(&self.binding))
    }
    fn on_use(&self, event: &BrokerUse<'_>) {
        let outcome = match event.outcome {
            BrokerOutcome::Completed => "completed",
            BrokerOutcome::Denied(_) => "denied",
            BrokerOutcome::Indeterminate(_) => "indeterminate",
            BrokerOutcome::Failed(_) => "failed",
        };
        self.observations.policy.lock().unwrap().push(format!(
            "{} {} {:?} {outcome}",
            event.label, event.audit_id, event.operation
        ));
    }
}

#[derive(Deserialize)]
struct Responder {
    host: String,
    listen: SocketAddr,
    token: String,
}

fn workload() -> Result<WorkloadStartRequest> {
    let path = std::env::var_os("WAMN_BROKER_REQUEST_COMPONENT")
        .context("set WAMN_BROKER_REQUEST_COMPONENT")?;
    let mut handler = WitInterface::from("wasi:http/incoming-handler@0.2.2");
    handler.config.insert("host", "broker");
    let mut client = WitInterface::from("wasmcloud:credential-broker/http-client@0.1.0");
    client.name = Some("upstream".into());
    Ok(WorkloadStartRequest {
        workload_id: uuid::Uuid::new_v4().to_string(),
        workload: Workload {
            owner: Some(WorkloadOwner::new(
                "WorkloadDeployment",
                "broker-request",
                "study",
            )?),
            namespace: "test".into(),
            name: "broker-request".into(),
            service: None,
            annotations: std::collections::HashMap::new(),
            plugin_secrets: vec![],
            volumes: vec![],
            host_interfaces: vec![handler, client],
            components: vec![Component {
                name: "broker-request".into(),
                bytes: std::fs::read(path)?.into(),
                pool_size: 1,
                max_invocations: 100,
                max_concurrency: 1,
                ..Default::default()
            }],
        },
    })
}

async fn call(
    addr: SocketAddr,
    host: &str,
    method: &Method,
    path: &str,
    timeout: Option<Duration>,
) -> Result<(String, Bytes)> {
    let stream = TcpStream::connect(addr).await?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, host);
    if let Some(duration) = timeout {
        request = request.header("x-first-byte-ns", duration.as_nanos().to_string());
    }
    let body = if method == Method::PUT {
        request = request.header(CONTENT_TYPE, "application/json");
        Bytes::from(serde_json::to_vec(&json!({"name":"Part 7"}))?)
    } else {
        Bytes::new()
    };
    let response = sender.send_request(request.body(Full::new(body))?).await?;
    ensure!(
        response.headers().contains_key("x-broker-response"),
        "missing guest response"
    );
    let result = match response.headers().get("x-broker-error") {
        Some(name) => name.to_str()?.to_owned(),
        None => response.status().as_u16().to_string(),
    };
    Ok((result, response.into_body().collect().await?.to_bytes()))
}

impl Observations {
    fn report(&self) -> String {
        let outgoing: Vec<_> = self
            .outgoing
            .lock()
            .unwrap()
            .drain(..)
            .map(|exchange| {
                let e = exchange.lock().unwrap();
                format!(
                    "{} sent={} response={:?} received={}",
                    e.request,
                    e.sent.len(),
                    e.response,
                    e.received.len()
                )
            })
            .collect();
        let router = std::mem::take(&mut *self.router.lock().unwrap());
        let policy = std::mem::take(&mut *self.policy.lock().unwrap());
        format!("wrapper={outgoing:?} router={router:?} policy={policy:?}")
    }
}

async fn study(config: &Responder) -> Result<()> {
    let observations = Arc::new(Observations::default());
    let lease = Arc::new(LeasedSource::default());
    let source = Arc::clone(&lease);
    let policy = Policy {
        binding: Arc::new(ClientBinding::new(Presenter::Bearer(source)).to(&config.host, 443)),
        observations: Arc::clone(&observations),
    };
    let router = StudyRouter {
        inner: DevRouter::default(),
        observations: Arc::clone(&observations),
    };
    let outgoing = Outgoing {
        inner: DefaultOutgoingHandler::default(),
        observations: Arc::clone(&observations),
    };
    let ingress = Ingress::builder(router, "127.0.0.1:0".parse()?)
        .outgoing_handler(outgoing)
        .build()
        .await?;
    let addr = ingress.addr();
    let host = HostBuilder::new()
        .with_engine(wamn_engine::engine::build_engine(&[])?)
        .with_http_handler(Arc::new(ingress))
        .with_plugin(Arc::new(WasmcloudBroker::new(Arc::new(policy))))?
        .build()?
        .start()
        .await?;
    let started = host.workload_start(workload()?).await?.workload_status;
    ensure!(
        started.workload_state == WorkloadState::Running,
        "broker workload did not start"
    );

    let renew = |value: &str| {
        lease.renew(
            SecretBytes::new(value.as_bytes().to_vec()),
            Duration::from_secs(300),
        );
    };
    let mut failures = Vec::new();
    let mut reports = Vec::new();
    for (case, method, path, expected) in [
        ("part", Method::GET, "/part/7", Some(200)),
        ("update", Method::PUT, "/part/7", Some(200)),
        ("wrong", Method::GET, "/part/7", Some(401)),
        ("renewed", Method::GET, "/part/7", Some(200)),
        ("revoked", Method::GET, "/part/7", None),
        ("missing", Method::GET, "/part/missing", Some(404)),
        ("failure", Method::GET, "/part/fail", Some(500)),
        ("slow", Method::GET, "/part/slow", None),
        ("unbound", Method::GET, "/part/7", None),
    ] {
        match case {
            "part" | "renewed" | "missing" => renew(&config.token),
            "wrong" => renew(&uuid::Uuid::new_v4().to_string()),
            "revoked" => lease.revoke(),
            _ => {}
        }
        let target = if case == "unbound" {
            "unbound.invalid"
        } else {
            &config.host
        };
        let timeout = (case == "slow").then_some(Duration::from_secs(2));
        let (actual, body) = call(addr, target, &method, path, timeout)
            .await
            .unwrap_or_else(|error| (format!("ingress error: {error:#}"), Bytes::new()));
        let description = format!("{case} {method} {path}");
        if let Some(status) = expected {
            let wrong_body = case == "part"
                && serde_json::from_slice::<Value>(&body).ok()
                    != Some(json!({"number":"7","name":"Part 7"}));
            if actual != status.to_string() || wrong_body {
                let detail = if wrong_body { " with part 7 JSON" } else { "" };
                failures.push(format!(
                    "{description} expected {status}{detail}, got {actual}"
                ));
            }
        }
        reports.push(format!(
            "{description} got {actual} {}",
            observations.report()
        ));
    }
    for line in reports {
        println!("{line}");
    }
    host.workload_stop(WorkloadStopRequest {
        workload_id: started.workload_id,
    })
    .await?;
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires: env:WAMN_HTTPS_RESPONDER"]
async fn broker_study() -> Result<()> {
    let path = std::env::var_os("WAMN_HTTPS_RESPONDER").context("set WAMN_HTTPS_RESPONDER")?;
    let config: Responder = serde_json::from_slice(&std::fs::read(path)?)
        .map_err(|_| anyhow::anyhow!("invalid WAMN_HTTPS_RESPONDER JSON"))?;
    let listener = TcpListener::bind(config.listen).await?;
    tokio::select! {
        result = wamn_http_responder::serve(listener, config.token.clone(), std::io::sink()) => result.context("serve responder"),
        result = study(&config) => result,
    }
}
