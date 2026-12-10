//! HTTP client for loading examples through application routes.

use anyhow::{Context as _, ensure};
use hyper::Method;
use serde_json::{Value, json};
use url::{Host, Url};
use wamn_cli::AppClient;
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
    client: AppClient,
    url: &'a str,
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
    pub(super) fn new(url: &'a Url) -> anyhow::Result<Self> {
        Ok(Self {
            client: AppClient::from_env(url, HttpClient::shared()?)?,
            url: url.as_str().trim_end_matches('/'),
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
        self.client.call(method, path, input).await
    }
}
