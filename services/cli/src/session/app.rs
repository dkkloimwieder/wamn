//! Call mounted application routes with CLI credentials.

use std::fmt;

use anyhow::{Context as _, bail, ensure};
use hyper::{Method, header::AUTHORIZATION};
use serde_json::Value;
use url::Url;
use wamn_http_client::HttpClient;

use super::ControlHost;
use crate::route_request;

/// A client for application routes that uses the CLI session.
pub struct AppClient {
    host: ControlHost,
    http: HttpClient,
}

impl fmt::Debug for AppClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("AppClient").finish_non_exhaustive()
    }
}

impl AppClient {
    /// Use WAMN_TOKEN if set, or select the saved session for the application.
    /// Route calls go through `http`.
    pub fn from_env(url: &Url, http: HttpClient) -> anyhow::Result<Self> {
        Ok(Self {
            host: ControlHost::from_env(Some(url.to_string()))?,
            http,
        })
    }

    /// Call a route under the API base and return its single response value.
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        input: Option<Value>,
    ) -> anyhow::Result<Value> {
        let route = path.split('?').next().unwrap_or(path);
        let url = format!("{}{path}", self.host.url.trim_end_matches('/'));
        let mut response = self
            .host
            .send(async |token| {
                let request = self
                    .http
                    .request(method.clone(), &url)
                    .header(AUTHORIZATION, route_request::bearer(token)?);
                let request = match &input {
                    Some(input) => request.json(&[input]),
                    None => request,
                };
                let response = request
                    .send()
                    .await
                    .with_context(|| format!("call {route}"))?;
                Ok((response.status(), response))
            })
            .await?;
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
