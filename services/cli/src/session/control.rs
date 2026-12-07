//! Select CLI credentials and use them for authenticated routes.

use std::env::VarError;

use anyhow::{Context as _, bail, ensure};
use hyper::StatusCode;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::Value;
use wamn_registry::{OrgId, name::org_audience};

use crate::{component_verbs, route_request};

use super::{SessionFile, control_url, session_audience, session_url};

pub(crate) struct ControlHost {
    url: String,
    credentials: Credentials,
    audience: Option<String>,
}

enum Credentials {
    Supplied(SecretString),
    Saved(SessionFile),
}

impl ControlHost {
    pub(crate) fn from_env(app_url: Option<String>) -> anyhow::Result<Self> {
        let url = app_url.map_or_else(control_url, Ok)?;
        let (url, credentials) = match std::env::var("WAMN_TOKEN") {
            Ok(token) => {
                ensure!(
                    !token.trim().is_empty(),
                    "the selected session token is empty"
                );
                (url, Credentials::Supplied(token.into()))
            }
            Err(VarError::NotPresent) => {
                let target = session_url(&url)?;
                let origin = match std::env::var("WAMN_CONTROL_URL") {
                    Ok(configured) => session_url(&configured).ok(),
                    Err(VarError::NotPresent) => None,
                    Err(error) => return Err(error).context("read WAMN_CONTROL_URL"),
                };
                // An environment host can use its org's sign-in on the same HTTPS port.
                let origin = origin
                    .filter(|origin| {
                        origin.port() == target.port()
                            && origin.host_str().zip(target.host_str()).is_some_and(
                                |(org_host, app_host)| {
                                    org_host == app_host
                                        || app_host
                                            .strip_suffix(&format!(".{org_host}"))
                                            .is_some_and(|prefix| {
                                                prefix.parse::<wamn_registry::EnvName>().is_ok()
                                            })
                                },
                            )
                    })
                    .unwrap_or_else(|| target.clone());
                (
                    target.into(),
                    Credentials::Saved(SessionFile::for_url(origin)?),
                )
            }
            Err(VarError::NotUnicode(_)) => bail!("WAMN_TOKEN must contain valid Unicode"),
        };
        Ok(Self {
            url,
            credentials,
            audience: None,
        })
    }

    pub(crate) fn for_org_from_env(org: &OrgId) -> anyhow::Result<Self> {
        let mut host = Self::from_env(None)?;
        host.audience = Some(org_audience(org));
        Ok(host)
    }

    pub(crate) async fn call(&self, operation: &str, value: &Value) -> anyhow::Result<Value> {
        let route = component_verbs::route(operation)?;
        let request = |token: &str| {
            if let Some(audience) = &self.audience {
                ensure!(
                    session_audience(token)? == *audience,
                    "the selected session token is for a different org"
                );
            }
            route_request::request(&self.url, token, route, value)
        };
        let response = match &self.credentials {
            Credentials::Supplied(token) => {
                route_request::send(request(token.expose_secret())?).await
            }
            Credentials::Saved(file) => {
                let session = file.current().await?;
                let response = route_request::send(request(&session.access_token)?)
                    .await
                    .context("call control route")?;
                if response.status() == StatusCode::UNAUTHORIZED {
                    let renewed = file.renew(Some(&session.access_token)).await?;
                    route_request::send(request(&renewed.access_token)?).await
                } else {
                    Ok(response)
                }
            }
        }
        .context("call control route")?;
        component_verbs::answer(operation, response)
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
