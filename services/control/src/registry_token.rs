//! Exchange a short-lived Kubernetes identity for org registry access.

use anyhow::{Context as _, ensure};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use http_body_util::BodyExt as _;
use k8s_openapi::api::{
    authentication::v1::{TokenRequest, TokenRequestSpec},
    core::v1::ServiceAccount,
};
use kube::{Resource as _, api::PostParams, client::Body};
use serde::Deserialize;
use wamn_http_client::HttpClient;
use wamn_kubernetes_client::client::{KubernetesApi, REQUEST_TIMEOUT};
use wamn_platform_install::release_chart::PodRegistry;
use wamn_registry::{OrgId, name::publish_service_account};
use wamn_routes::host_wire::RegistryTokenIssueResult;

const LIFETIME: i64 = 900;
const ENDPOINT: &str = "https://sts.googleapis.com/v1/token";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PushIdentity {
    project: String,
    cluster_issuer: String,
    #[cfg(test)]
    #[serde(skip)]
    endpoint: Option<String>,
}

#[derive(Deserialize)]
struct Reply {
    status: Subject,
}

#[derive(Deserialize)]
struct Subject {
    token: String,
    #[serde(rename = "expirationTimestamp")]
    expiration: DateTime<Utc>,
}

#[derive(Deserialize)]
struct Access {
    access_token: String,
    expires_in: Option<i64>,
}

pub(crate) struct Registry {
    publishing: String,
    identity: Option<PushIdentity>,
}

impl Registry {
    pub(crate) fn new(
        mut registry: String,
        pod: Option<PodRegistry>,
        identity: Option<PushIdentity>,
    ) -> Self {
        if let Some(pod) = pod
            && let Some((authority, _)) = registry.split_once('/')
            && authority == pod.address
        {
            registry.replace_range(..authority.len(), &pod.publishing);
        }
        Self {
            publishing: registry,
            identity,
        }
    }

    pub(crate) async fn issue(
        &self,
        api: &KubernetesApi,
        org: &OrgId,
    ) -> anyhow::Result<RegistryTokenIssueResult> {
        let registry = self.publishing.clone();
        match &self.identity {
            Some(identity) => identity.issue(api, org, registry).await,
            None => Ok(RegistryTokenIssueResult {
                registry,
                username: None,
                password: None,
                expires_at: None,
            }),
        }
    }
}

impl PushIdentity {
    async fn issue(
        &self,
        api: &KubernetesApi,
        org: &OrgId,
        registry: String,
    ) -> anyhow::Result<RegistryTokenIssueResult> {
        let audience = format!("{}.svc.id.goog", self.project);
        let subject = tokio::time::timeout(REQUEST_TIMEOUT, create(api, org, &audience))
            .await
            .map_err(anyhow::Error::from)
            .flatten()
            .context("create the push identity token")?;
        let endpoint = ENDPOINT;
        #[cfg(test)]
        let endpoint = self.endpoint.as_deref().unwrap_or(endpoint);
        exchange(endpoint, &audience, &self.cluster_issuer, subject, registry)
            .await
            .context("exchange the push identity token")
    }
}

async fn create(api: &KubernetesApi, org: &OrgId, audience: &str) -> anyhow::Result<Subject> {
    ensure!(api.namespace == *org, "unexpected control namespace");
    let token = TokenRequest {
        spec: TokenRequestSpec {
            audiences: vec![audience.into()],
            expiration_seconds: Some(LIFETIME),
            ..TokenRequestSpec::default()
        },
        ..TokenRequest::default()
    };
    // Like read_secret, avoid Client::request logging a malformed response.
    let request = kube::core::Request::new(ServiceAccount::url_path(&(), Some(&api.namespace)))
        .create_subresource(
            "token",
            &publish_service_account(org),
            &PostParams::default(),
            serde_json::to_vec(&token)?,
        )?
        .map(Body::from);
    let response = api
        .client()
        .send(request)
        .await
        .context("Kubernetes request failed")?;
    let status = response.status();
    ensure!(status.is_success(), "Kubernetes HTTP {status}");
    let invalid = || anyhow::anyhow!("invalid Kubernetes response (HTTP {status})");
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|_| invalid())?
        .to_bytes();
    let subject = serde_json::from_slice::<Reply>(&bytes)
        .map_err(|_| invalid())?
        .status;
    ensure!(!subject.token.is_empty(), invalid());
    Ok(subject)
}

async fn exchange(
    endpoint: &str,
    audience: &str,
    issuer: &str,
    subject: Subject,
    registry: String,
) -> anyhow::Result<RegistryTokenIssueResult> {
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(
            "grant_type",
            "urn:ietf:params:oauth:grant-type:token-exchange",
        )
        .append_pair("subject_token_type", "urn:ietf:params:oauth:token-type:jwt")
        .append_pair(
            "requested_token_type",
            "urn:ietf:params:oauth:token-type:access_token",
        )
        .append_pair("scope", "https://www.googleapis.com/auth/cloud-platform")
        .append_pair(
            "audience",
            &format!("identitynamespace:{audience}:{issuer}"),
        )
        .append_pair("subject_token", &subject.token)
        .finish();
    let request = hyper::Request::post(endpoint)
        .header(
            hyper::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(form.into())?;
    let now = Utc::now();
    let response = HttpClient::shared()?
        .send(request, REQUEST_TIMEOUT, 16 * 1024)
        .await
        .context("STS request failed")?;
    let status = response.status();
    ensure!(status.is_success(), "STS HTTP {status}");
    let invalid = || anyhow::anyhow!("invalid STS response (HTTP {status})");
    let access: Access = serde_json::from_slice(response.body()).map_err(|_| invalid())?;
    let expires = match access.expires_in {
        Some(seconds) => TimeDelta::try_seconds(seconds)
            .and_then(|duration| now.checked_add_signed(duration))
            .ok_or_else(invalid)?,
        None => subject.expiration.min(now + TimeDelta::seconds(LIFETIME)),
    };
    ensure!(!access.access_token.is_empty() && expires > now, invalid());
    Ok(RegistryTokenIssueResult {
        registry,
        username: Some("oauth2accesstoken".into()),
        password: Some(access.access_token),
        expires_at: Some(expires.to_rfc3339_opts(SecondsFormat::Secs, true)),
    })
}

#[cfg(test)]
pub(crate) mod tests;
