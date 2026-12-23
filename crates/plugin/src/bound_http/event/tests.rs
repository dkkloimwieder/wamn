use super::{Header, safe_headers};

fn logged(name: &str, value: &str) -> serde_json::Value {
    let header = Header {
        name: name.into(),
        value: value.into(),
    };
    safe_headers(
        std::iter::once((header.name.as_str(), header.value.as_slice())),
        &[],
        false,
        &mut false,
    )[0][1]
        .take()
}

#[test]
fn target_redacts_query_values_and_bare_parts() {
    for (path, expected) in [
        ("/orders?token=private", "/orders?token=redacted"),
        ("/orders?private", "/orders?redacted"),
        ("/orders?a=1&private", "/orders?a=redacted&redacted"),
    ] {
        assert_eq!(super::redacted_target(None, path), expected, "{path}");
    }
}

#[test]
fn signed_urls_in_request_and_response_headers() {
    use super::super::tests::{answer, capture, fields, request, response};
    use super::{CallEvent, InvocationScopes, Severity};

    let (_subscriber, lines) = capture();
    let headers = || {
        ["Location", "Content-Location", "Referer", "Link"]
            .into_iter()
            .flat_map(|name| {
                ["/orders?X-Amz-Signature=abc", "/orders"].map(|path| Header {
                    name: name.into(),
                    value: if name == "Link" {
                        format!("<{path}>").into_bytes()
                    } else {
                        path.into()
                    },
                })
            })
            .collect()
    };
    let mut request = request();
    request.headers = headers();
    let mut response = response(200);
    response.headers = headers();
    let result = Ok(response);
    for log_payload in [false, true] {
        let scopes = InvocationScopes::default();
        let mut event = CallEvent::new(&scopes, "call", "web", &request);
        event.answer = Some(answer(Severity::Info, log_payload));
        event.finish(&result);
        let data = fields(&lines.try_recv().unwrap());
        for field in ["request_headers", "response_headers"] {
            for (i, header) in request.headers.iter().enumerate() {
                assert_eq!(data[field][i][0], header.name);
                assert_eq!(data[field][i][1], "redacted");
            }
        }
    }
}

#[test]
fn other_headers_mask_urls_and_keep_plain_values() {
    for (name, value, expected) in [
        (
            "Content-Security-Policy",
            "report-uri https://example.org/report",
            "redacted",
        ),
        ("Refresh", "0; url=/next?token=hidden", "redacted"),
        ("Content-Type", "application/json", "application/json"),
    ] {
        assert_eq!(logged(name, value), expected, "{name}");
    }
}

#[test]
fn credential_and_unresolved_policy_mask_even_the_path() {
    let headers = [Header {
        name: "Location".into(),
        value: b"/private?token=hidden".to_vec(),
    }];
    for (custom, unresolved) in [(Some("location"), false), (None, true)] {
        assert_eq!(
            safe_headers(
                headers
                    .iter()
                    .map(|h| (h.name.as_str(), h.value.as_slice())),
                &[custom],
                unresolved,
                &mut false
            )[0][1],
            "redacted"
        );
    }
}

#[test]
fn unanswered_device_writes_are_uncertain_even_with_a_guest_key() {
    use super::super::tests::{capture, fields, request};
    use super::{CallEvent, ConnectionError, InvocationScopes, Severity};
    use crate::scope_registry::Authority;

    let (_subscriber, lines) = capture();
    for (method, dispatched, uncertain) in [
        ("POST", true, true),
        ("put", true, true),
        ("DELETE", true, true),
        ("GET", true, false),
        ("head", true, false),
        ("OPTIONS", true, false),
        ("PATCH", false, false),
    ] {
        let scopes = InvocationScopes::default();
        scopes.update::<Authority, _>("call", |_| ());
        let mut request = request();
        request.method = method.into();
        request.idempotency_key = Some("guest".into());
        let mut event = CallEvent::new(&scopes, "call", "printer", &request);
        event.edge_level = Some(Severity::Info);
        event.attempts.observed.dispatched = dispatched;
        event.finish(&Err(ConnectionError::Timeout));
        assert_eq!(
            scopes.read::<Authority, _>("call", |a| a.http_outcome_unknown),
            Some(uncertain)
        );
        assert_eq!(
            fields(&lines.try_recv().unwrap())["effect"] == "uncertain",
            uncertain
        );
    }
}
