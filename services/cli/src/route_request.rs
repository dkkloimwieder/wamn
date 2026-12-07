//! Build requests for the CLI’s control and application routes.

use anyhow::Context as _;
use serde_json::{Value, json};
use wamn_routes::{HostAttachment, read_query::encode_read_query};

pub(crate) fn request(
    host_url: &str,
    token: &str,
    attachment: &HostAttachment,
    value: &Value,
) -> anyhow::Result<hyper::Request<http_body_util::Full<bytes::Bytes>>> {
    let mut url = format!(
        "{}{}",
        host_url.trim_end_matches('/'),
        attachment.path().context("route path")?
    );
    let body = if attachment.method() == "GET" {
        let query = encode_read_query(value.as_object().context("read request object")?);
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query);
        }
        Vec::new()
    } else {
        let request_id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
            .to_string();
        serde_json::to_vec(&json!([{"request_id":request_id,"value":value}]))?
    };
    hyper::Request::builder()
        .method(attachment.method())
        .uri(url)
        .header(hyper::header::AUTHORIZATION, bearer(token)?)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(http_body_util::Full::new(bytes::Bytes::from(body)))
        .context("build control request")
}

pub(crate) fn bearer(token: &str) -> anyhow::Result<hyper::header::HeaderValue> {
    let mut authorization = hyper::header::HeaderValue::from_str(&format!("Bearer {token}"))
        .context("encode bearer authorization")?;
    authorization.set_sensitive(true);
    Ok(authorization)
}

/// Send CLI requests through the platform HTTP transport.
pub(crate) async fn send(
    request: hyper::Request<http_body_util::Full<bytes::Bytes>>,
) -> anyhow::Result<hyper::Response<bytes::Bytes>> {
    use http_body_util::BodyExt as _;
    let (parts, body) = request.into_parts();
    let body = body.collect().await?.to_bytes();
    wamn_http_client::HttpClient::shared()?
        .send(
            hyper::Request::from_parts(parts, body),
            std::time::Duration::from_secs(60),
            16 * 1024 * 1024,
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_request_keeps_the_mounted_api_base() {
        let (_, attachment) = wamn_routes::HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation.name() == "role.create")
            .expect("the application declares role.create");
        let request = request(
            "https://dev.acme.example.test/shop/stock/api/",
            "token",
            attachment,
            &json!({"role":"clerk"}),
        )
        .expect("build a request for the mounted app");
        assert_eq!(request.method(), hyper::Method::POST);
        assert_eq!(
            request.uri().path(),
            "/shop/stock/api/wamn_control/role/create"
        );
    }
}
