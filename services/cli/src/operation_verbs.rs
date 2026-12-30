//! Deployment operations through the authenticated control host.

use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use hyper::StatusCode;
use serde_json::{Value, json};
use tokio::time::Instant;
use wamn_http_client::HttpError;
use wamn_registry::{EnvName, ProjectId};
use wamn_routes::host_wire::EnvJob;

use crate::component_verbs::StatusError;
pub(crate) use crate::session::ControlHost;

// The Job deadline is fifteen minutes. Allow time for scheduling and status delivery.
pub(crate) const POLL_LIMIT: Duration = Duration::from_mins(16);

fn retry_status_read(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<HttpError>()
        .is_some_and(HttpError::is_transport_failure)
        || error.downcast_ref::<StatusError>().is_some_and(|error| {
            matches!(
                error.status,
                StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
            )
        })
}

impl ControlHost {
    pub(crate) async fn project(
        &self,
        operation: &str,
        project: &wamn_registry::ProjectId,
        env: &wamn_registry::EnvName,
        mut value: Value,
    ) -> anyhow::Result<()> {
        value["project"] = serde_json::json!(project);
        value["env"] = serde_json::json!(env);
        self.run_value(operation, value, "operation.status").await
    }

    pub(crate) async fn env(
        &self,
        operation: &str,
        triple: &wamn_registry::Triple,
        mut value: Value,
    ) -> anyhow::Result<()> {
        value["project"] = triple.project.as_str().into();
        value["env"] = serde_json::json!(&triple.env);
        self.run_value(operation, value, "env.operation_status")
            .await
    }

    async fn run_value(
        &self,
        operation: &str,
        mut value: Value,
        status_operation: &str,
    ) -> anyhow::Result<()> {
        let started = self.call(operation, &value).await?;
        let deadline = Instant::now() + POLL_LIMIT;
        let mut target = json!({"job":started["job"]});
        for field in ["project", "env"] {
            if let Some(input) = value.get_mut(field) {
                target[field] = input.take();
            }
        }
        self.wait(operation, status_operation, &target, false, deadline)
            .await
    }

    pub(crate) async fn change_status(
        &self,
        operation: &str,
        project: &ProjectId,
        env: Option<&EnvName>,
    ) -> anyhow::Result<()> {
        if let Some(env) = env {
            let mut target = json!({"project":project,"env":env});
            let answer = self.call(operation, &target).await?;
            let deadline = Instant::now() + POLL_LIMIT;
            target["job"] = answer["job"].as_str().context("operation Job name")?.into();
            return self
                .wait(operation, "env.operation_status", &target, true, deadline)
                .await
                .with_context(|| format!("{operation} failed in {env}"));
        }
        let mut answer = self.call(operation, &json!({"project":project})).await?;
        let jobs: Vec<EnvJob> =
            serde_json::from_value(answer.get_mut("jobs").context("project Jobs")?.take())?;
        // The Jobs start together, so they share one limit.
        let deadline = Instant::now() + POLL_LIMIT;
        let mut failures = Vec::new();
        for EnvJob { env, job } in jobs {
            let target = json!({"project":project, "env":env, "job":job});
            if let Err(error) = self
                .wait(operation, "env.operation_status", &target, true, deadline)
                .await
            {
                failures.push(format!("{env}: {error:#}"));
            }
        }
        ensure!(failures.is_empty(), "{}", failures.join(", "));
        Ok(())
    }

    async fn wait(
        &self,
        operation: &str,
        status_operation: &str,
        target: &Value,
        show_env: bool,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        let job = target["job"].as_str().context("operation Job name")?;
        let mut last_error = None;
        tokio::time::timeout_at(deadline, async {
            let mut previous = Value::Null;
            loop {
                if !previous.is_null() || last_error.is_some() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                let mut status = match self.call(status_operation, target).await {
                    Ok(status) => {
                        last_error = None;
                        status
                    }
                    Err(error) if retry_status_read(&error) => {
                        if last_error.is_none() {
                            eprintln!("Could not read Job status. Retrying.");
                        }
                        last_error = Some(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let state = status["state"].take();
                let name = state.as_str().context("operation state")?;
                if state != previous {
                    let progress = if show_env {
                        json!({"env":target["env"], "job":job, "state":name})
                    } else {
                        json!({"job":job, "state":name})
                    };
                    println!("{progress}");
                }
                match name {
                    "succeeded" | "failed" => {
                        println!("{}", status["log"].as_str().context("operation log tail")?);
                        ensure!(name == "succeeded", "{operation} Job {job} failed");
                        return Ok(());
                    }
                    "pending" | "running" => previous = state,
                    state => bail!("{operation} Job {job} returned unknown state {state}"),
                }
            }
        })
        .await
        .map_err(|elapsed| last_error.unwrap_or_else(|| elapsed.into()))
        .with_context(|| format!("timed out waiting for {operation} Job {job}"))?
    }
}

/// Parse the existing org/env/project CLI coordinate.
pub(crate) fn parse_coordinate(value: &str) -> anyhow::Result<wamn_registry::Triple> {
    let parts: Vec<_> = value.split('/').collect();
    let [org, env, project] = parts.as_slice() else {
        anyhow::bail!("a coordinate is org/env/project");
    };
    let org = org.parse()?;
    let project = project.parse()?;
    let env = env.parse()?;
    wamn_registry::name::validate_project_env(&org, &project, &env)?;
    Ok(wamn_registry::Triple::new(org, env, project))
}
