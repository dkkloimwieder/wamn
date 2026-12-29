use super::*;
use crate::bound_http::tests::{capture, fields};
use std::sync::Arc;
use wamn_app::app_config::{AppComponent, AppConfig, AppOperation};
use wamn_app::ingress::{Header, SignatureObservation, SignedConnection};
use wamn_engine::{app::WorkloadRoutes, invocation_trace::InvocationTrace};

fn request(state: RequestState) -> InboundRequest {
    let operation = "shop:orders/read@1.0.0";
    let route = json!([{
        "attachment_id":"hook","method":"POST","path":"/hook","sealed_operation_id":operation,
        "body_limit":1024,"supports_changes": false, "operation_deadline_ms":30000,
        "auth_policy":{"modes":["signature"],"header":"X-Mac","credential":"org:company:webhook"}
    }]);
    let policy = AppOperation {
        handler: None,
        component: "shop".into(),
        public: true,
        read_models: None,
        host_transaction: false,
        type_: None,
        idempotency_key: None,
        envelope_maximum: None,
        signed_result: None,
    };
    let app = Arc::new(AppConfig {
        org: "company".parse().unwrap(),
        project: "sales".parse().unwrap(),
        env: "prod".parse().unwrap(),
        app: "shop".parse().unwrap(),
        grant_cache_seconds: 0,
        screen_topics: std::collections::BTreeMap::new(),
        connections: vec![],
        components: vec![AppComponent {
            name: "shop".into(),
            package: "shop".parse().unwrap(),
            base_packages: std::collections::BTreeSet::new(),
            digest: wamn_digest::bytes_sha256(b"shop"),
            connections: vec![],
            schema: None,
            edge_connections: false,
            written_join_order: false,
            operations: [(operation.parse().unwrap(), policy)].into(),
        }],
    });
    let routes = WorkloadRoutes::read(
        &[(wamn_routes::HTTP_ROUTES_CONFIG.into(), route.to_string())].into(),
        Arc::clone(&app),
    )
    .unwrap();
    InboundRequest {
        started: tokio::time::Instant::now(),
        trace: InvocationTrace::capture(),
        routes: Arc::new(routes),
        attachment_id: "hook".parse().unwrap(),
        app: Some(app),
        workload: "router".into(),
        headers: vec![
            Header {
                name: "x-mac".into(),
                value: "private".into(),
            },
            Header {
                name: "accept".into(),
                value: "text/plain".into(),
            },
        ],
        observed: SignatureObservation::default(),
        body: RequestBody::Unauthenticated,
        principal: None,
        operation_failure: None,
        state,
        write,
    }
}

#[test]
fn unresolved_refusals_hide_all_values_and_body_metadata() {
    let (_guard, lines) = capture();
    for (reason, level) in [
        (SignatureFailure::MissingSignature, "warn"),
        (SignatureFailure::UnboundConnection, "critical"),
    ] {
        let mut event = request(RequestState::Refused(401));
        event.app = None;
        event.observed.failure = Some(reason);
        drop(event);
        let line = lines.try_recv().unwrap();
        let data = fields(&line);
        assert_eq!(line["severity"], level);
        assert_eq!(line["audience"], "platform");
        assert_eq!(line["project"], "sales");
        assert_eq!(data["policy"], "unresolved");
        assert_eq!(data["request_headers"][1][1], "redacted");
        assert_eq!(line["request_body"], "__wamn_nope");
        assert_eq!(data["request_body_disposition"], "unauthenticated");
        assert!(data.get("request_body_size").is_none());
    }
}

#[test]
fn resolved_refusals_apply_the_connection_threshold_and_hide_the_body() {
    use Severity::{Critical, Error, Info, Warn};
    use SignatureFailure::{InactiveConnection, InvalidSignature, UnreadableSecret};

    let (_guard, lines) = capture();
    let id = uuid::Uuid::new_v4();
    for (reason, name, level) in [
        (InvalidSignature, "invalid_signature", Warn),
        (InactiveConnection, "inactive_connection", Critical),
        (UnreadableSecret, "unreadable_secret", Critical),
    ] {
        for threshold in [Info, Error] {
            let mut event = request(RequestState::Refused(401));
            event.observed = SignatureObservation {
                failure: Some(reason),
                connection_id: Some(id),
                connection: Some(SignedConnection {
                    credential_header: CredentialHeader::None,
                    integration_type: "http".parse().unwrap(),
                    log_level: threshold,
                    log_payload: true,
                }),
            };
            drop(event);
            if threshold == Error && level == Warn {
                assert!(lines.try_recv().is_err());
                continue;
            }
            let line = lines.try_recv().unwrap();
            assert!(lines.try_recv().is_err());
            let data = fields(&line);
            assert_eq!(line["severity"], level.as_str());
            assert_eq!(line["connection_id"], id.to_string());
            assert_eq!(data["failure"], name);
            assert_eq!(data["policy"], "resolved");
            assert_eq!(data["status"], 401);
            assert_eq!(data["request_headers"][0], json!(["x-mac", "redacted"]));
            assert_eq!(data["request_headers"][1], json!(["accept", "text/plain"]));
            assert_eq!(data["request_body_disposition"], "unauthenticated");
            assert!(data.get("request_body_size").is_none());
        }
    }
}

#[test]
fn signed_requests_mask_both_credential_headers_even_with_payload_logging() {
    let (_guard, lines) = capture();
    for log_payload in [false, true] {
        for (credential_header, plain_value) in [
            (CredentialHeader::Named("x-stamp".into()), "text/plain"),
            (CredentialHeader::Unreadable, "redacted"),
        ] {
            let mut event = request(RequestState::Responded(200));
            event.headers.push(Header {
                name: "X-Stamp".into(),
                value: "private".into(),
            });
            event.observed.connection = Some(SignedConnection {
                credential_header,
                integration_type: "http".parse().unwrap(),
                log_level: Severity::Info,
                log_payload,
            });
            drop(event);
            let data = fields(&lines.try_recv().unwrap());
            assert_eq!(data["policy"], "resolved");
            assert_eq!(data["request_headers"][0], json!(["x-mac", "redacted"]));
            assert_eq!(data["request_headers"][1], json!(["accept", plain_value]));
            assert_eq!(data["request_headers"][2], json!(["X-Stamp", "redacted"]));
        }
    }
}

#[test]
fn trusted_context_and_response_levels_follow_connection_settings() {
    use Severity::{Error, Info, Warn};
    let (_guard, lines) = capture();
    for (status, level) in [(200, Info), (400, Warn), (500, Error)] {
        for threshold in [Info, Warn, Error] {
            let mut event = request(RequestState::Responded(status));
            event.observed.connection = Some(SignedConnection {
                credential_header: CredentialHeader::None,
                integration_type: "http".parse().unwrap(),
                log_level: threshold,
                log_payload: false,
            });
            event.observed.connection_id = Some(uuid::Uuid::nil());
            event.body = RequestBody::Length(12);
            event.principal = Some("service".into());
            drop(event);
            if level < threshold {
                assert!(lines.try_recv().is_err());
                continue;
            }
            let line = lines.try_recv().unwrap();
            let data = fields(&line);
            assert_eq!(line["severity"], level.as_str());
            assert_eq!(line["audience"], "application");
            assert_eq!(line["org"], "company");
            assert_eq!(line["env"], "prod");
            assert_eq!(line["project"], "sales");
            assert_eq!(line["app"], "shop");
            assert_eq!(
                line["component"],
                wamn_registry::resource_names::INGRESS_COMPONENT
            );
            assert_eq!(line["operation"], "shop:orders/read@1.0.0");
            assert_eq!(line["workload"], "router");
            assert_eq!(line["connection_id"], uuid::Uuid::nil().to_string());
            assert_eq!(data["route"], "/hook");
            assert_eq!(data["method"], "POST");
            assert_eq!(data["principal"], "service");
            assert_eq!(data["integration_type"], "http");
            assert_eq!(data["policy"], "resolved");
            assert_eq!(data["request_headers"][0][1], "redacted");
            assert_eq!(data["request_headers"][1][1], "text/plain");
            assert_eq!(data["request_body_disposition"], "disabled");
            assert_eq!(data["request_body_size"], 12);
            assert_eq!(line["request_body"], "__wamn_nope");
            assert_eq!(data["response_body_disposition"], "unobserved");
            assert!(data.get("response_body_size").is_none());
            assert!(line.get("response_body").is_none());
        }
    }
}

#[test]
fn unfinished_has_no_status_and_reports_known_failures() {
    let (_guard, lines) = capture();
    for (failure, level) in [(None, "warn"), (Some("terminal"), "error")] {
        let mut event = request(RequestState::Unfinished);
        event.operation_failure = failure;
        drop(event);
        let line = lines.try_recv().unwrap();
        let data = fields(&line);
        assert_eq!(line["severity"], level);
        assert_eq!(data["outcome"], "unfinished");
        assert!(data.get("status").is_none());
        assert_eq!(
            data.get("failure").and_then(serde_json::Value::as_str),
            failure
        );
    }
}
