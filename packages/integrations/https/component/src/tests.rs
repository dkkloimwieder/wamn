use super::*;

fn input(method: &str, path: &str, name: &str, body: &str) -> SendRequest {
    SendRequest {
        method: method.into(),
        path: path.into(),
        headers: vec![contract::Header {
            name: name.into(),
            value: "custom".into(),
        }],
        body: JsonValue {
            encoded_json: body.into(),
        },
    }
}

#[test]
fn accepts_supported_methods_and_preserves_path_and_query() {
    for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
        let request = prepare(input(method, "/items?a=1", "X-Item", "null")).unwrap();
        assert_eq!(request.method, method);
        assert_eq!(request.path_and_query, "/items?a=1");
        assert_eq!(request.requirement, "upstream");
        assert!(request.body.is_none());
        assert!(
            matches!(request.headers.as_slice(), [header] if header.name == "X-Item" && header.value == b"custom")
        );
    }
}

#[test]
fn refuses_invalid_fields() {
    for (method, path, name, field) in [
        ("get", "/", "X", "value.method"),
        ("HEAD", "/", "X", "value.method"),
        ("GET", "items", "X", "value.path"),
        ("GET", "/", "", "value.headers"),
        ("GET", "/", "bad name", "value.headers"),
        ("GET", "/", "bad:name", "value.headers"),
    ] {
        assert!(matches!(prepare(input(method, path, name, "null")),
            Err(SendError::InvalidInput(detail)) if detail.field == field));
    }
}

#[test]
fn sends_json_and_defaults_content_type() {
    for body in [r#""null""#, "false", "0", "[]", "{}"] {
        let mut data = input("POST", "/", "X", body);
        data.headers.clear();
        let request = prepare(data).unwrap();
        assert_eq!(request.body.as_deref(), Some(body.as_bytes()));
        assert!(
            matches!(request.headers.as_slice(), [header] if header.name == "content-type" && header.value == b"application/json")
        );
    }
}

#[test]
fn keeps_caller_content_type_only_with_a_body() {
    let request = prepare(input("PUT", "/", "Content-Type", "{}")).unwrap();
    assert!(
        matches!(request.headers.as_slice(), [header] if header.name == "Content-Type" && header.value == b"custom")
    );
    let empty = prepare(input("PUT", "/", "Content-Type", "null")).unwrap();
    assert!(empty.headers.is_empty());
    assert!(empty.body.is_none());
}

#[test]
fn maps_connection_failures() {
    for error in [
        ConnectionError::Unbound,
        ConnectionError::Incompatible,
        ConnectionError::AuthorityDenied,
        ConnectionError::AttestationInvalid,
        ConnectionError::Unauthorized,
    ] {
        assert!(matches!(connection_error(&error), SendError::InternalError));
    }
    for error in [
        ConnectionError::CredentialUnavailable,
        ConnectionError::Transport(String::new()),
    ] {
        assert!(matches!(connection_error(&error), SendError::Retry));
    }
    assert!(matches!(
        connection_error(&ConnectionError::Timeout),
        SendError::Timeout
    ));
}

fn response(status: u16, body: &[u8]) -> Response {
    Response {
        external_system: None,
        status,
        headers: vec![Header {
            name: "X-Item".into(),
            value: b"yes".to_vec(),
        }],
        body: body.to_vec(),
    }
}

#[test]
fn reports_upstream_status() {
    for status in [199, 300, 503] {
        assert!(
            matches!(response_parts(response(status, &[])), Err(SendError::UpstreamError(detail)) if detail.observed == status.to_string())
        );
    }
}

#[test]
fn returns_headers_and_json_text_or_empty_body() {
    for (body, expected) in [
        ("", Value::Null),
        ("text", Value::from("text")),
        ("[1]", serde_json::json!([1])),
    ] {
        let result = response_parts(response(200, body.as_bytes())).unwrap();
        assert_eq!(result.status, 200);
        assert_eq!(
            serde_json::from_str::<Value>(&result.headers.encoded_json).unwrap(),
            serde_json::json!({"x-item":"yes"})
        );
        assert_eq!(
            serde_json::from_str::<Value>(&result.body.encoded_json).unwrap(),
            expected
        );
    }
}
