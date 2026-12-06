//! HTTP client for loading examples through application routes.

use anyhow::{Context as _, bail, ensure};
use hyper::Method;
use serde_json::{Value, json};
use url::{Host, Url};
use wamn_digest::canonical_json_sha256;
use wamn_http_client::HttpClient;

pub(super) fn example_request_id(
    namespace: &str,
    url: &str,
    path: &str,
    record: &[&str],
) -> String {
    let hash = canonical_json_sha256(&json!([namespace, url, path, record]));
    let bytes = *hash
        .as_bytes()
        .first_chunk::<16>()
        .expect("SHA-256 has 32 bytes");
    uuid::Builder::from_custom_bytes(bytes)
        .into_uuid()
        .to_string()
}

pub(super) struct App<'a> {
    http: HttpClient,
    url: &'a str,
    token: &'a str,
}

pub(super) fn app_url(input: &str) -> anyhow::Result<Url> {
    let url = Url::parse(input).context("parse --app-url")?;
    ensure!(
        url.path().trim_end_matches('/').ends_with("/api")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "--app-url must name an application API base"
    );
    // The local kind ingress serves CLI calls on HTTP under wamn.localhost.
    let local = match url.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        Some(Host::Domain(domain)) => {
            let domain = domain.strip_suffix('.').unwrap_or(domain);
            domain == "localhost" || domain.ends_with(".localhost")
        }
        None => false,
    };
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && local),
        "--app-url requires HTTPS outside loopback and localhost"
    );
    Ok(url)
}

impl<'a> App<'a> {
    pub(super) fn new(url: &'a Url, token: &'a str) -> anyhow::Result<Self> {
        Ok(Self {
            http: HttpClient::shared()?,
            url: url.as_str().trim_end_matches('/'),
            token,
        })
    }

    pub(super) fn url(&self) -> &str {
        self.url
    }

    pub(super) async fn call(
        &self,
        method: Method,
        path: &str,
        input: Option<Value>,
    ) -> anyhow::Result<Value> {
        let route = path.split('?').next().unwrap_or(path);
        let request = self
            .http
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(self.token);
        let request = match input {
            Some(input) => request.json(&[input]),
            None => request,
        };
        let mut response = request
            .send()
            .await
            .with_context(|| format!("call {route}"))?;
        let status = response.status();
        ensure!(status.is_success(), "{route} returned HTTP {status}");

        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("read {route} response"))?
        {
            ensure!(
                body.len() + chunk.len() <= 1024 * 1024,
                "{route} response exceeds 1 MiB"
            );
            body.extend_from_slice(&chunk);
        }
        let [mut answer]: [Value; 1] = serde_json::from_slice(&body)
            .map_err(|_| anyhow::anyhow!("{route} did not return one response element"))?;
        if let Some(code) = answer["error"]["code"].as_str() {
            if code == "unique_violation" {
                bail!("{route} refused a duplicate value ({code})");
            }
            bail!("{route} refused the request ({code})");
        }
        answer
            .as_object_mut()
            .and_then(|answer| answer.remove("value"))
            .with_context(|| format!("{route} refused the request or returned no value"))
    }
}
