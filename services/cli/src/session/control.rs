//! Select CLI credentials and use them for authenticated routes.

use std::env::VarError;

use anyhow::{Context as _, bail, ensure};
use hyper::StatusCode;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::Value;
use url::Url;
use wamn_registry::{
    EnvName, OrgId,
    name::{MANAGEMENT_LABEL, org_audience},
};

use crate::{component_verbs, route_request};

use super::{SessionFile, control_url, session_audience, session_url};

pub(crate) struct ControlHost {
    pub(super) url: String,
    credentials: Credentials,
    audience: Option<String>,
}

enum Credentials {
    Supplied(SecretString),
    Saved(SessionFile),
}

fn shares_management_session(origin: &Url, target: &Url) -> bool {
    let Some((MANAGEMENT_LABEL, apex)) = origin.domain().and_then(|host| host.split_once('.'))
    else {
        return false;
    };
    let Some(host) = target.domain() else {
        return false;
    };
    origin.port() == target.port()
        && (host == apex
            || host
                .split_once('.')
                .is_some_and(|(env, suffix)| suffix == apex && env.parse::<EnvName>().is_ok()))
}

impl ControlHost {
    pub(crate) fn from_env(app_url: Option<String>) -> anyhow::Result<Self> {
        let url = app_url.map_or_else(control_url, Ok)?;
        Self::select(
            url,
            std::env::var("WAMN_TOKEN"),
            std::env::var("WAMN_CONTROL_URL"),
            SessionFile::for_url,
        )
    }

    fn select(
        url: String,
        token: Result<String, VarError>,
        configured: Result<String, VarError>,
        session_file: impl FnOnce(Url) -> anyhow::Result<SessionFile>,
    ) -> anyhow::Result<Self> {
        let (url, credentials) = match token {
            Ok(token) => {
                ensure!(
                    !token.trim().is_empty(),
                    "the selected session token is empty"
                );
                (url, Credentials::Supplied(token.into()))
            }
            Err(VarError::NotPresent) => {
                let target = session_url(&url)?;
                let origin = match configured {
                    Ok(configured) => session_url(&configured).ok(),
                    Err(VarError::NotPresent) => None,
                    Err(error) => return Err(error).context("read WAMN_CONTROL_URL"),
                };
                let url = target.to_string();
                let origin = origin
                    .filter(|origin| shares_management_session(origin, &target))
                    .unwrap_or(target);
                (url, Credentials::Saved(session_file(origin)?))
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

    pub(crate) async fn check_session(&self) -> anyhow::Result<()> {
        if let Credentials::Saved(file) = &self.credentials {
            file.current(&self.url).await?;
        }
        Ok(())
    }

    pub(crate) async fn call(&self, operation: &str, value: &Value) -> anyhow::Result<Value> {
        let route = component_verbs::route(operation)?;
        let response = self
            .send(async |token| {
                let request = route_request::request(&self.url, token, route, value)?;
                let response = route_request::send(request)
                    .await
                    .context("call control route")?;
                Ok((response.status(), response))
            })
            .await?;
        component_verbs::answer(operation, response)
    }

    pub(super) async fn send<T>(
        &self,
        call: impl AsyncFn(&str) -> anyhow::Result<(StatusCode, T)>,
    ) -> anyhow::Result<T> {
        let send = async |token: &str| {
            if let Some(audience) = &self.audience {
                ensure!(
                    session_audience(token)? == *audience,
                    "the selected session token is for a different org"
                );
            }
            call(token).await
        };
        let (_, response) = match &self.credentials {
            Credentials::Supplied(token) => send(token.expose_secret()).await,
            Credentials::Saved(file) => {
                let session = file.current(&self.url).await?;
                let (status, response) = send(&session.access_token).await?;
                if status == StatusCode::UNAUTHORIZED {
                    drop(response);
                    let renewed = file.renew(Some(&session.access_token)).await?;
                    send(&renewed.access_token).await
                } else {
                    Ok((status, response))
                }
            }
        }?;
        Ok(response)
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
