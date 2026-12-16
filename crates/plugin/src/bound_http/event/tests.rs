use super::{Header, safe_headers};

fn logged(name: &str, value: &str) -> serde_json::Value {
    let header = Header {
        name: name.into(),
        value: value.into(),
    };
    safe_headers(&[header], &[], false, &mut false)[0][1].take()
}

#[test]
fn signed_urls_in_request_and_response_headers() {
    // Both directions pass through this same function even with payload capture off.
    let url = "https://alice:private@example.org/orders?X-Amz-Signature=abc&token=hidden#part";
    let expected =
        "https://redacted@example.org/orders?X-Amz-Signature=redacted&token=redacted#redacted";
    for name in ["Location", "Content-Location", "Referer"] {
        assert_eq!(logged(name, url), expected);
    }
    let links = format!(
        r#"<{url}>; title="next, page"; anchor="/a?key=private", <//bob@example.org/more?token=hidden#end>; rel=next"#
    );
    assert_eq!(
        logged("Link", &links),
        format!("<{expected}>, <//redacted@example.org/more?token=redacted#redacted>")
    );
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
            safe_headers(&headers, &[custom], unresolved, &mut false)[0][1],
            "redacted"
        );
    }
}
