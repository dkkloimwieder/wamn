use serde_json::{Value, json};
use std::sync::{Arc, mpsc};
use tracing_subscriber::{Layer as _, filter::filter_fn, layer::SubscriberExt as _};
use uuid::Uuid;
use wamn_app::{InvocationLifetime, app_config::AppConfig};
use wamn_authority::connection::ConnectionError;
use wamn_connection::bound_http::{
    Attempt, BoundHttp, Call, Header, Observation, Request, Response, Target,
};
use wamn_connection::connection::{ConnectionInvocation, InvocationEntry};
use wamn_connection::connection_credentials::ConnectionCredentials;
use wamn_connection::connection_facts::{ConnectionAnswer, ConnectionFacts};
use wamn_connection::connection_memory::{ConnectionFact, ConnectionStatus};
use wamn_connection::invocation::{ReleaseContext, Scope};
use wamn_connection::project_connections::store::ConnectionGeneration;
use wamn_engine::invocation_scope::{InvocationExecution, InvocationScopes};
use wamn_log_event::{JsonLayer, Severity};
use wamn_postgres::{StaticCredentialProvider, WamnPostgres};

use super::{ConnectionHttp, event::CallEvent};
use crate::host_policy::CONNECTION_HOST_POLICY;

pub(crate) fn capture() -> (tracing::subscriber::DefaultGuard, mpsc::Receiver<Value>) {
    capture_calls(false)
}

pub(crate) fn capture_calls(
    include_warnings: bool,
) -> (tracing::subscriber::DefaultGuard, mpsc::Receiver<Value>) {
    let (tx, rx) = mpsc::channel();
    let layer = JsonLayer {
        service: "test",
        writer: move |ref line: Vec<u8>| tx.send(serde_json::from_slice(line).unwrap()).unwrap(),
    }
    .with_filter(filter_fn(move |metadata| {
        metadata.target() == wamn_log_event::CONNECTION_TARGET
            || (include_warnings && *metadata.level() <= tracing::Level::WARN)
    }));
    (
        tracing::subscriber::set_default(tracing_subscriber::registry().with(layer)),
        rx,
    )
}

pub(crate) fn fields(line: &Value) -> Value {
    serde_json::from_str(line["fields_json"].as_str().unwrap()).unwrap()
}

pub(super) fn request() -> Request {
    Request {
        method: "POST".into(),
        path_and_query: "/send?a=private&a=hidden&b=1=2".into(),
        headers: vec![],
        body: Some("hello".into()),
        idempotency_key: None,
    }
}

pub(super) fn response(status: u16) -> Response {
    Response {
        status,
        headers: vec![],
        body: b"reply".to_vec(),
        external_system: None,
    }
}

pub(crate) fn answer(log_level: Severity, log_payload: bool) -> Arc<ConnectionAnswer> {
    http_answer(
        log_level,
        log_payload,
        "api_key",
        json!({
            "primary-authority": "http://example.org/",
            "tls-verification": "disabled",
            "auth": {"in":"header","name":"x-custom"}
        }),
    )
}

fn http_answer(
    log_level: Severity,
    log_payload: bool,
    auth: &str,
    parameters: Value,
) -> Arc<ConnectionAnswer> {
    Arc::new(ConnectionAnswer::new(
        ConnectionFact {
            active_generation: 1,
            log_level,
            log_payload,
            status: ConnectionStatus::Active,
            credential_id: None,
            service_principal_id: Uuid::new_v4().to_string().parse().unwrap(),
            authority: None,
        },
        ConnectionGeneration {
            name: "web".into(),
            integration_type: "http".parse().unwrap(),
            auth_type: auth.into(),
            external_system: None,
            parameters,
        },
    ))
}

fn facts() -> ConnectionFacts {
    let database = Arc::new(WamnPostgres::with_provider(Arc::new(
        StaticCredentialProvider::default(),
    )));
    ConnectionFacts::new(
        Arc::new(ConnectionCredentials::for_org(
            &"acme".parse().unwrap(),
            None,
        )),
        &database,
        &"acme--dev--shop".parse().unwrap(),
        &"shop".parse().unwrap(),
        &"dev".parse().unwrap(),
    )
}

#[test]
fn connection_errors_keep_their_level_without_policy_or_status() {
    use ConnectionError::*;
    let (_subscriber, lines) = capture();
    for (error, outcome, level) in [
        (Unbound, "unbound", "critical"),
        (Incompatible, "incompatible", "critical"),
        (AuthorityDenied, "authority_denied", "critical"),
        (AttestationInvalid, "attestation_invalid", "critical"),
        (CredentialUnavailable, "credential_unavailable", "critical"),
        (Unauthorized, "unauthorized", "critical"),
        (Timeout, "timeout", "error"),
        (ClientUnavailable, "client_unavailable", "error"),
        (ResponseLost, "response_lost", "error"),
        (Transport("private".into()), "transport", "error"),
    ] {
        CallEvent::new(&InvocationScopes::default(), "call", "web", &request()).finish(&Err(error));
        let line = lines.try_recv().unwrap();
        let data = fields(&line);
        assert_eq!(line["severity"], level);
        assert_eq!(data["outcome"], outcome);
        assert_eq!(data["policy"], "unresolved");
        assert!(data.get("status").is_none());
        assert_eq!(
            data["effect"].as_str(),
            (outcome == "transport").then_some("uncertain")
        );
        assert_eq!(line["request_body"], "__wamn_nope");
        assert_eq!(data["request_body_disposition"], "disabled");
        assert_eq!(data["response_body_disposition"], "none");
        assert!(!line.to_string().contains("private"));
    }
}

#[test]
fn http_levels_include_the_threshold() {
    use Severity::*;
    let (_subscriber, lines) = capture();
    for (status, level) in [
        (200, Info),
        (399, Info),
        (400, Warn),
        (499, Warn),
        (500, Error),
        (600, Error),
    ] {
        for threshold in [Trace, Debug, Info, Warn, Error, Critical] {
            let request = request();
            let scopes = InvocationScopes::default();
            let mut event = CallEvent::new(&scopes, "call", "web", &request);
            event.answer = Some(answer(threshold, false));
            event.finish(&Ok(response(status)));
            if level >= threshold {
                let line = lines.try_recv().unwrap();
                assert_eq!(line["severity"], level.as_str());
                assert_eq!(line["response_body"], "__wamn_nope");
                assert_eq!(fields(&line)["response_body_disposition"], "disabled");
            } else {
                assert!(lines.try_recv().is_err());
            }
        }
    }
}

#[test]
fn both_directions_hide_credentials_and_retain_repeated_safe_values() {
    let (_subscriber, lines) = capture();
    let headers = || {
        [
            "Authorization",
            "proxy-Authorization",
            "Cookie",
            "Set-Cookie",
            "X-Custom",
            "X-Api-Key",
            "X-Session-Id",
            "X-Amz-Security-Token",
            "X-Signature",
        ]
        .into_iter()
        .map(|name| Header {
            name: name.into(),
            value: b"private".to_vec(),
        })
        .chain(["one", "two"].map(|value| Header {
            name: "X-Tag".into(),
            value: value.into(),
        }))
        .collect()
    };
    let request = Request {
        headers: headers(),
        body: Some(vec![0xff].into()),
        ..request()
    };
    let response = Response {
        headers: headers(),
        body: vec![b'a'; 1_048_577],
        ..response(400)
    };
    let scopes = InvocationScopes::default();
    let mut event = CallEvent::new(&scopes, "call", "web", &request);
    event.answer = Some(answer(Severity::Warn, true));
    event.finish(&Ok(response));
    let line = lines.try_recv().unwrap();
    let data = fields(&line);
    assert!(!line.to_string().contains("private"));
    assert_eq!(
        data["target"],
        "http://example.org/send?a=redacted&a=redacted&b=redacted"
    );
    for field in ["request_headers", "response_headers"] {
        let values = data[field].as_array().unwrap();
        for (i, header) in request.headers.iter().enumerate() {
            assert_eq!(values[i][0], header.name);
            if header.name != "X-Tag" {
                assert_eq!(values[i][1], "redacted");
            }
        }
        assert_eq!(
            &values[values.len() - 2..],
            &[json!(["X-Tag", "one"]), json!(["X-Tag", "two"])]
        );
    }
    assert_eq!(data["request_body_disposition"], "binary");
    assert_eq!(line["request_body"], "__wamn_nope");
    assert_eq!(data["response_body_disposition"], "cut");
    assert_eq!(data["response_body_size"], 1_048_577);
    assert_eq!(line["response_body"].as_str().unwrap().len(), 1_048_576);
}

#[tokio::test]
async fn missing_binding_keeps_trusted_identity_only() {
    let (_subscriber, lines) = capture();
    let plugin = ConnectionHttp::new(
        Arc::default(),
        Arc::new(Exchange::Success),
        &CONNECTION_HOST_POLICY,
    );
    let request = || super::Request {
        requirement: "web".into(),
        method: "GET".into(),
        path_and_query: "/send".into(),
        headers: vec![],
        body: None,
        idempotency_key: None,
    };
    assert!(matches!(
        plugin.send("unknown", request()).await,
        Err(ConnectionError::AttestationInvalid)
    ));
    let line = lines.try_recv().unwrap();
    assert_eq!(line["audience"], "platform");
    assert!(fields(&line).get("principal").is_none());

    let app = Arc::new(AppConfig {
        org: "acme".parse().unwrap(),
        env: "dev".parse().unwrap(),
        project: "shop".parse().unwrap(),
        app: "sales".parse().unwrap(),
        grant_cache_seconds: 60,
        screen_topics: std::collections::BTreeMap::new(),
        connections: vec![],
        components: vec![],
    });
    let principal = Uuid::new_v4().to_string();
    plugin.scopes.update::<Scope, _>("call", |s| {
        s.context = Some(Arc::new(
            ReleaseContext::new(app, Arc::new(facts())).unwrap(),
        ));
        s.principal = Some(principal.parse().unwrap());
        s.invocation = Some(ConnectionInvocation {
            entry: InvocationEntry::Route,
            package_id: "sales".parse().unwrap(),
            component_digest: wamn_digest::bytes_sha256(b"sales"),
            component: "orders".parse().unwrap(),
            operation: "send".parse().unwrap(),
        });
    });
    assert!(matches!(
        plugin.send("call", request()).await,
        Err(ConnectionError::Unbound)
    ));
    let line = lines.try_recv().unwrap();
    assert_eq!(line["audience"], "application");
    assert_eq!(line["app"], "sales");
    assert_eq!(line["component"], "orders");
    assert_eq!(fields(&line)["principal"], principal);
    assert_eq!(fields(&line)["requirement"], "web");
    assert!(line.get("connection_id").is_none());
}

#[derive(Debug, Copy, Clone)]
enum Exchange {
    Success,
    Failure,
    RetryLost,
    Lost,
    Pending,
    Sent,
    RetryTimeout,
}

#[async_trait::async_trait]
impl BoundHttp for Exchange {
    async fn attempt_observed(
        &self,
        _: &Call<'_>,
        attempt: Attempt<'_>,
        observed: &mut Observation,
    ) -> Result<(Response, Option<String>), ConnectionError> {
        match self {
            Self::Sent => {
                observed.dispatched = true;
                std::future::pending().await
            }
            Self::Pending => std::future::pending().await,
            Self::RetryLost if attempt.rejected.is_none() => {
                Ok((response(403), Some("rejected".into())))
            }
            Self::Lost | Self::RetryLost => {
                observed.partial = Some(Response {
                    headers: vec![Header {
                        name: "X-Tag".into(),
                        value: b"one".to_vec(),
                    }],
                    body: b"part".to_vec(),
                    ..response(502)
                });
                Err(ConnectionError::ResponseLost)
            }
            _ if attempt.rejected.is_none() => Ok((response(401), Some("rejected".into()))),
            Self::Success => Ok((response(201), None)),
            Self::Failure => Err(ConnectionError::Transport("private".into())),
            Self::RetryTimeout => {
                observed.dispatched = true;
                Err(ConnectionError::Timeout)
            }
        }
    }
}

async fn exchange(transport: Exchange) -> Result<Response, ConnectionError> {
    run_call(
        transport,
        answer(Severity::Info, true),
        Arc::new(InvocationExecution::default()),
    )
    .await
}

async fn run_call(
    transport: impl BoundHttp + 'static,
    answer: Arc<ConnectionAnswer>,
    execution: Arc<dyn InvocationLifetime>,
) -> Result<Response, ConnectionError> {
    let plugin = ConnectionHttp::new(Arc::default(), Arc::new(transport), &CONNECTION_HOST_POLICY);
    active_call(&plugin, answer, execution, &request()).await
}

async fn active_call(
    plugin: &ConnectionHttp,
    answer: Arc<ConnectionAnswer>,
    execution: Arc<dyn InvocationLifetime>,
    request: &Request,
) -> Result<Response, ConnectionError> {
    let mut event = CallEvent::new(&plugin.scopes, "call", "web", request);
    let call = Call {
        facts: &facts(),
        connection: Uuid::new_v4(),
        target: Target::Local,
        execution: &execution,
        host_policy: plugin.host_policy,
        request,
        principal: &|| None,
    };
    event.connection = Some(call.connection);
    let answer = event.answer.insert(answer);
    let result = plugin
        .send_active(
            &call,
            answer,
            std::future::ready(Ok(Some(Arc::clone(answer)))),
            &mut event.attempts,
        )
        .await;
    event.finish(&result);
    result
}

#[tokio::test]
async fn dropped_patch_and_failed_retry_record_unknown_even_when_logging_is_disabled() {
    use crate::scope_registry::Authority;

    let (_subscriber, lines) = capture();
    for transport in [Exchange::Sent, Exchange::RetryTimeout] {
        let plugin =
            ConnectionHttp::new(Arc::default(), Arc::new(transport), &CONNECTION_HOST_POLICY);
        plugin.scopes.update::<Authority, _>("call", |_| ());
        let mut request = request();
        request.method = "pAtCh".into();
        {
            let mut call = std::pin::pin!(active_call(
                &plugin,
                answer(Severity::Critical, false),
                Arc::new(InvocationExecution::default()),
                &request
            ));
            match transport {
                Exchange::Sent => assert!(futures_util::poll!(&mut call).is_pending()),
                _ => assert_eq!(call.await.unwrap().status, 401),
            }
        }
        assert_eq!(
            plugin
                .scopes
                .read::<Authority, _>("call", |record| record.outcome_unknown),
            Some(true)
        );
        assert!(lines.try_recv().is_err());
    }
}

#[tokio::test]
async fn timeout_after_dispatch_on_retry_has_uncertain_effect() {
    let (_subscriber, lines) = capture();
    assert_eq!(exchange(Exchange::RetryTimeout).await.unwrap().status, 401);
    assert_eq!(fields(&lines.try_recv().unwrap())["effect"], "uncertain");
}

#[tokio::test(start_paused = true)]
async fn dropped_call_emits_once_without_a_status() {
    let (_subscriber, lines) = capture();
    {
        let mut call = std::pin::pin!(exchange(Exchange::Pending));
        assert!(futures_util::poll!(&mut call).is_pending());
        tokio::time::advance(std::time::Duration::from_millis(7)).await;
    }
    let line = lines.try_recv().unwrap();
    let data = fields(&line);
    assert_eq!(line["severity"], "warn");
    assert_eq!(data["duration_ms"], 7);
    assert_eq!(data["outcome"], "cancelled");
    assert_eq!(data["cancelled"], true);
    assert!(data.get("status").is_none());
    assert!(lines.try_recv().is_err());
}

#[tokio::test]
async fn one_event_reports_the_returned_response_and_any_failed_retry() {
    let (_subscriber, lines) = capture();
    for (transport, status) in [(Exchange::Success, 201), (Exchange::Failure, 401)] {
        assert_eq!(exchange(transport).await.unwrap().status, status);
        let line = lines.try_recv().unwrap();
        let data = fields(&line);
        assert_eq!(data["outcome"], "responded");
        assert_eq!(data["status"], status);
        assert_eq!(line["request_body"], "hello");
        assert_eq!(data["request_body_disposition"], "present");
        assert_eq!(line["response_body"], "reply");
        if status == 401 {
            assert_eq!(data["failed_attempt"], json!({"outcome":"transport"}));
            assert_eq!(data["effect"], "uncertain");
            assert_eq!(line["severity"], "error");
        } else {
            assert!(data.get("failed_attempt").is_none());
            assert_eq!(line["severity"], "info");
        }
        assert!(lines.try_recv().is_err());
    }
}

#[tokio::test]
async fn lost_response_reports_only_observed_bytes() {
    let (_subscriber, lines) = capture();
    assert!(matches!(
        exchange(Exchange::Lost).await,
        Err(ConnectionError::ResponseLost)
    ));
    let line = lines.try_recv().unwrap();
    let data = fields(&line);
    assert_eq!(data["status"], 502);
    assert_eq!(data["response_headers"], json!([["X-Tag", "one"]]));
    assert_eq!(line["response_body"], "part");
    assert_eq!(data["response_body_observed"], 4);
    assert_eq!(data["response_body_size_complete"], false);
    assert!(data.get("response_body_size").is_none());
}

#[tokio::test]
async fn failed_retry_keeps_its_status_separate_from_the_returned_body() {
    let (_subscriber, lines) = capture();
    assert_eq!(exchange(Exchange::RetryLost).await.unwrap().status, 403);
    let line = lines.try_recv().unwrap();
    let data = fields(&line);
    assert_eq!(data["status"], 403);
    assert_eq!(
        data["failed_attempt"],
        json!({"outcome":"response_lost","status":502})
    );
    assert_eq!(line["response_body"], "reply");
    assert!(data.get("response_body_observed").is_none());
    assert!(lines.try_recv().is_err());
}

#[test]
fn failed_retry_meets_error_threshold_and_preserves_the_returned_response() {
    use ConnectionError::*;
    let (_subscriber, lines) = capture();
    let request = request();
    let mut returned = response(403);
    returned.headers.push(Header {
        name: "X-Tag".into(),
        value: b"first".to_vec(),
    });
    let result = Ok(returned);
    for (failure, outcome, level) in [
        (Transport("private".into()), "transport", "error"),
        (ResponseLost, "response_lost", "error"),
        (Timeout, "timeout", "error"),
        (ClientUnavailable, "client_unavailable", "error"),
        (CredentialUnavailable, "credential_unavailable", "critical"),
    ] {
        let scopes = InvocationScopes::default();
        let mut event = CallEvent::new(&scopes, "call", "web", &request);
        event.answer = Some(answer(Severity::Error, true));
        event.attempts.failed = Some(failure);
        event.finish(&result);
        let line = lines.try_recv().unwrap();
        let data = fields(&line);
        assert_eq!(line["severity"], level);
        assert_eq!(data["outcome"], "responded");
        assert_eq!(data["status"], 403);
        assert_eq!(data["response_headers"], json!([["X-Tag", "first"]]));
        assert_eq!(line["response_body"], "reply");
        assert_eq!(data["failed_attempt"]["outcome"], outcome);
        assert!(data.get("cancelled").is_none());
    }
}

#[tokio::test]
async fn invocation_cancellation_keeps_the_transport_result_before_and_after_the_head() {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use wamn_http::transport::HttpTransport;

    // The local address policy refuses loopback. Keep both peers on this host.
    let route = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    route.connect("192.0.2.1:9").unwrap();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_send_buffer_size(8192).unwrap();
    socket
        .bind((route.local_addr().unwrap().ip(), 0).into())
        .unwrap();
    let listener = socket.listen(1).unwrap();
    let address = listener.local_addr().unwrap();
    let (_subscriber, lines) = capture();
    for during_body in [false, true] {
        let answer = http_answer(
            Severity::Error,
            false,
            "none",
            json!({
                "primary-authority": format!("http://{address}/"),
                "tls-verification": "disabled"
            }),
        );
        let execution = Arc::new(InvocationExecution::default());
        let call = run_call(
            HttpTransport::new().unwrap(),
            answer,
            Arc::clone(&execution) as Arc<dyn InvocationLifetime>,
        );
        let server = async {
            let (mut peer, _) = listener.accept().await.unwrap();
            let mut headers = BufReader::new(&mut peer).lines();
            while let Some(line) = headers.next_line().await.unwrap() {
                if line.is_empty() {
                    break;
                }
            }
            if during_body {
                // Exceed the socket buffers so the client must read frames before cancellation.
                peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2000000\r\n\r\n")
                    .await
                    .unwrap();
                peer.write_all(&vec![b'a'; 1_048_576]).await.unwrap();
            }
            execution.cancel();
            peer
        };
        tokio::pin!(call);
        let _peer = tokio::select! {
            peer = server => peer,
            result = &mut call => panic!("call ended before cancellation: {result:?}"),
        };
        let result = call.await;
        let line = lines.try_recv().unwrap();
        let data = fields(&line);
        assert_eq!(line["severity"], "error");
        assert_eq!(data["cancelled"], true);
        assert_eq!(data["effect"], "uncertain");
        if during_body {
            assert!(matches!(result, Err(ConnectionError::ResponseLost)));
            assert_eq!(data["outcome"], "response_lost");
            assert_eq!(data["status"], 200);
            assert!(data["response_body_observed"].as_u64().unwrap() > 0);
            assert_eq!(data["response_body_size_complete"], false);
        } else {
            assert!(matches!(result, Err(ConnectionError::Transport(_))));
            assert_eq!(data["outcome"], "transport");
            assert!(data.get("status").is_none());
        }
        assert!(lines.try_recv().is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn transport_times_out_before_invocation_cancellation() {
    use tokio::time::{Duration, Instant};

    // Keep the listener open without answering the request.
    let route = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    route.connect("192.0.2.1:9").unwrap();
    let listener = tokio::net::TcpListener::bind((route.local_addr().unwrap().ip(), 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let answer = http_answer(
        Severity::Error,
        false,
        "none",
        json!({
            "primary-authority": format!("http://{address}/"),
            "tls-verification": "disabled"
        }),
    );
    let (_subscriber, lines) = capture();
    let deadline = Instant::now() + Duration::from_secs(3);
    let result = run_call(
        wamn_http::transport::HttpTransport::new().unwrap(),
        answer,
        Arc::new(InvocationExecution::new(deadline)),
    )
    .await;
    assert!(matches!(result, Err(ConnectionError::Timeout)));
    let data = fields(&lines.try_recv().unwrap());
    assert_eq!(data["outcome"], "timeout");
    assert!(data.get("cancelled").is_none());
    assert_eq!(data["effect"], "uncertain");
    assert!((deadline - Duration::from_secs(1)..deadline).contains(&Instant::now()));
}

#[tokio::test(start_paused = true)]
async fn short_invocation_times_out_before_dispatch() {
    use tokio::time::{Duration, Instant};

    let (_subscriber, lines) = capture();
    let start = Instant::now();
    let result = run_call(
        wamn_http::transport::HttpTransport::new().unwrap(),
        answer(Severity::Error, false),
        Arc::new(InvocationExecution::new(start + Duration::from_millis(500))),
    )
    .await;
    assert!(matches!(result, Err(ConnectionError::Timeout)));
    assert_eq!(Instant::now(), start);
    let data = fields(&lines.try_recv().unwrap());
    assert_eq!(data["outcome"], "timeout");
    assert!(data.get("effect").is_none());
}

#[tokio::test]
async fn cancelled_dns_keeps_the_authority_failure_without_a_destination_effect() {
    let (_subscriber, lines) = capture();
    let execution = Arc::new(InvocationExecution::default());
    execution.cancel();
    let result = run_call(
        wamn_http::transport::HttpTransport::new().unwrap(),
        answer(Severity::Critical, false),
        execution,
    )
    .await;
    assert!(matches!(result, Err(ConnectionError::AuthorityDenied)));
    let line = lines.try_recv().unwrap();
    let data = fields(&line);
    assert_eq!(line["severity"], "critical");
    assert_eq!(data["outcome"], "authority_denied");
    assert_eq!(data["cancelled"], true);
    assert!(data.get("effect").is_none());
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn https_request_uses_server() -> anyhow::Result<()> {
    use anyhow::Context as _;
    use wamn_authentication::authorization::Authorization;
    use wamn_engine::{
        invocation_trace::InvocationTrace,
        operation::{WamnOperation, node_types::NodeContext},
    };
    use wash_runtime::{
        host::{
            HostRef,
            http::{HostHandler, NullServer},
        },
        observability::{MeterKind, Meters},
        plugin::{HostPlugin, PluginBindings},
        types::{Component, Workload},
        wit::WitInterface,
    };
    let output =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/target/wamn");
    let values: Value = serde_json::from_slice(
        &std::fs::read(output.join("https-values.json"))
            .context("run cargo xtask prepare-tests")?,
    )?;
    let mut route = Component {
        name: serde_json::from_value(values["route"]["name"].clone())?,
        bytes: wat::parse_str(
            r#"(component (import "wamn:operation/operation@0.1.0" (instance)))"#,
        )?
        .into(),
        ..Default::default()
    };
    route.local_resources.config = serde_json::from_value(values["route"]["config"].clone())?;
    let config = route
        .local_resources
        .config
        .get_mut(wamn_app::app_config::APP_CONFIG)
        .context("route app")?;
    let mut app: AppConfig = serde_json::from_str(config)?;
    let server = app
        .components
        .iter_mut()
        .flat_map(|component| &mut component.connections)
        .find(|connection| connection.name.as_str() == "server")
        .context("server connection")?;
    let database = wamn_test_infrastructure::database::project().await?;
    let mut project = database.admin().await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut project).await?;
    let id = super::inactive::fixture_connection(&mut tx, "server", "http", json!({})).await?;
    sqlx::query("UPDATE platform.connection SET log_level = 'info' WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    server.connection_id = id.to_string();
    *config = serde_json::to_string(&app)?;
    let guest = Component {
        name: serde_json::from_value(values["components"][0]["name"].clone())?,
        bytes: std::fs::read(output.join("https/components/https.wasm"))?.into(),
        ..Default::default()
    };
    let scopes = Arc::new(InvocationScopes::default());
    let operations = Arc::new(WamnOperation::new(
        Arc::clone(&scopes) as _,
        Arc::clone(&scopes),
    ));
    let http = Arc::new(ConnectionHttp::new(
        Arc::clone(&scopes),
        Arc::new(Exchange::Success),
        &CONNECTION_HOST_POLICY,
    ));
    let interface = values["hostInterfaces"]
        .as_array()
        .context("host interfaces")?
        .iter()
        .find(|i| i["package"] == "connection")
        .context("connection interface")?;
    let plugins = [Arc::clone(&operations) as Arc<dyn HostPlugin>, http as _]
        .into_iter()
        .map(|p| (p.id(), p))
        .collect();
    let handler: Arc<dyn HostHandler> = Arc::new(NullServer::default());
    let workload = wamn_engine::engine::build_engine(&[])?
        .initialize_workload(
            "https",
            Workload {
                name: "https".into(),
                namespace: "test".into(),
                owner: None,
                plugin_secrets: vec![],
                annotations: std::collections::HashMap::default(),
                service: None,
                components: vec![route, guest],
                host_interfaces: vec![
                    WitInterface::from("wamn:operation/operation@0.1.0"),
                    serde_json::from_value(interface.clone())?,
                ],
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
    let components = workload.components();
    let components = components.read().await;
    let route = components
        .values()
        .find(|c| c.name() == wamn_registry::resource_names::INGRESS_COMPONENT)
        .context("ingress")?;
    let app = wamn_engine::app::bound_app_config(&scopes, route.id()).context("application")?;
    let binding = operations
        .binding(route.id())
        .context("operation binding")?;
    drop(components);
    let operation = "https:request/send@0.1.0".parse()?;
    let invocation = ConnectionInvocation::for_operation(&app, &operation)?;
    let pools = super::inactive::project_pools_for(&database, app.project.clone())?;
    let facts = Arc::new(Authorization::new(pools)).facts(Arc::clone(&app))?;
    let context = ReleaseContext::new(app, facts)?;
    let scope = scopes.enter("call".into(), [], InvocationTrace::capture())?;
    scopes.update::<Scope, _>(scope.id(), |s| {
        s.context = Some(Arc::new(context));
        s.invocation = Some(invocation);
    });
    let node = NodeContext {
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
    let input = json!([{"request_id":"test","value":{"method":"GET","path":"/part/7","headers":[],"body":null}}]);
    let (_subscriber, lines) = capture();
    binding
        .invoke(
            &scopes,
            Arc::from(scope.id()),
            operation,
            node,
            input.to_string(),
        )
        .await?
        .expect("request.send");
    let event = fields(&lines.try_recv()?);
    let outcome = event["outcome"].as_str().context("connection outcome")?;
    assert_eq!(outcome, "responded");
    Ok(())
}
