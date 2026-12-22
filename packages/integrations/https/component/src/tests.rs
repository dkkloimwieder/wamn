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
        let request = prepare(input(method, "/part?a=1", "X-Part", "null")).unwrap();
        assert_eq!(request.method, method);
        assert_eq!(request.path_and_query, "/part?a=1");
        assert_eq!(request.requirement, "server");
        assert!(request.idempotency_key.is_none());
        assert!(request.body.is_none());
        assert!(
            matches!(request.headers.as_slice(), [header] if header.name == "X-Part" && header.value == b"custom")
        );
    }
}

#[test]
fn moves_idempotency_key_out_of_headers() {
    for name in ["Idempotency-Key", "idempotency-key"] {
        let request = prepare(input("POST", "/?a=1", name, "null")).unwrap();
        assert_eq!(request.idempotency_key.as_deref(), Some("custom"));
        assert!(request.headers.is_empty());
    }
}

#[test]
fn refuses_invalid_or_repeated_idempotency_key() {
    let key = |name: &str, value: &str| contract::Header {
        name: name.into(),
        value: value.into(),
    };
    for headers in [
        vec![key("Idempotency-Key", "")],
        vec![key("Idempotency-Key", "bad\nvalue")],
        vec![
            key("Idempotency-Key", "first"),
            key("idempotency-key", "second"),
        ],
    ] {
        let data = SendRequest {
            headers,
            ..input("POST", "/part", "X", "null")
        };
        assert!(matches!(prepare(data),
            Err(SendError::InvalidInput(detail)) if detail.field == "value.headers"));
    }
}

#[test]
fn refuses_invalid_fields() {
    for (method, path, name, field) in [
        ("get", "/part", "X", "value.method"),
        ("HEAD", "/part", "X", "value.method"),
        ("GET", "/", "X", "value.path"),
        ("GET", "//part", "X", "value.path"),
        ("GET", "part", "X", "value.path"),
        ("GET", "/part", "", "value.headers"),
        ("GET", "/part", "bad name", "value.headers"),
        ("GET", "/part", "bad:name", "value.headers"),
    ] {
        assert!(matches!(prepare(input(method, path, name, "null")),
            Err(SendError::InvalidInput(detail)) if detail.field == field));
    }
}

#[test]
fn sends_json_and_defaults_content_type() {
    for body in [r#""null""#, "false", "0", "[]", "{}"] {
        let mut data = input("POST", "/part", "X", body);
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
    let request = prepare(input("PUT", "/part", "Content-Type", "{}")).unwrap();
    assert!(
        matches!(request.headers.as_slice(), [header] if header.name == "Content-Type" && header.value == b"custom")
    );
    let empty = prepare(input("PUT", "/part", "Content-Type", "null")).unwrap();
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
            name: "X-Part".into(),
            value: b"yes".to_vec(),
        }],
        body: body.to_vec(),
    }
}

#[test]
fn reports_http_status() {
    for status in [199, 300, 503] {
        assert!(
            matches!(response_parts(response(status, &[])), Err(SendError::HttpError(detail)) if detail.observed == status.to_string())
        );
    }
}

#[test]
fn returns_complete_http_error_text_up_to_64_kib() {
    let limit = "é".repeat(32_768);
    let oversized = format!("{limit}!");
    for (body, expected) in [
        ("failed".as_bytes(), Some("failed")),
        (&[], None),
        (&[0xff], None),
        (limit.as_bytes(), Some(limit.as_str())),
        (oversized.as_bytes(), None),
    ] {
        let Err(SendError::HttpError(detail)) = response_parts(response(400, body)) else {
            panic!("expected HTTP error");
        };
        assert_eq!(detail.body.as_deref(), expected);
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
            serde_json::json!({"x-part":"yes"})
        );
        assert_eq!(
            serde_json::from_str::<Value>(&result.body.encoded_json).unwrap(),
            expected
        );
    }
}
