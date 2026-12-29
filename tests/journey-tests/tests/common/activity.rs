//! Observe environment and project activity through control, web and capture.

use std::time::Duration;

use anyhow::{Context as _, ensure};
use futures_util::StreamExt as _;
use hyper::StatusCode;
use serde_json::{Value, json};
use tokio::time::{Instant, timeout};
use wamn_event::{Op, SourceEvent};
use wamn_kubernetes::web_release::{PACKAGE_DIGEST_ANNOTATION, RELEASE_REVISION_ANNOTATION};
use wamn_routes::host_wire::EnvJob;

use super::{
    App, Env, Org, Routes,
    host::{FIXTURE, app_objects, control},
    nats::capture_messages,
    request::until,
};

/// The CLI allows 16 minutes for a Job after submission, including the host drain.
pub const COMMAND_DEADLINE: Duration = Duration::from_mins(17);
pub const OBSERVE_DEADLINE: Duration = Duration::from_mins(5);
pub const CALL_DEADLINE: Duration = Duration::from_secs(10);

pub async fn command_status(
    org: &Org,
    operation: &str,
    input: Value,
    expected: &str,
) -> anyhow::Result<()> {
    let mut result = control(org, operation, input).await?;
    assert_eq!(result["status"], expected, "{operation}");
    let jobs: Vec<EnvJob> = if let Some(jobs) = result.get_mut("jobs") {
        serde_json::from_value(jobs.take())?
    } else {
        vec![EnvJob {
            env: serde_json::from_value(result["env"].take())?,
            job: serde_json::from_value(result["job"].take())?,
        }]
    };
    let project = result["project"].as_str().context("command project")?;
    for EnvJob { env, job } in jobs {
        until(
            COMMAND_DEADLINE,
            &format!("{operation} Job {job}"),
            || async {
                let target = json!({"project":project, "env":env, "job":job});
                let status = control(org, "env.operation_status", target).await?;
                match status["state"].as_str().context("Job state")? {
                    "pending" | "running" => Ok(None),
                    "succeeded" => Ok(Some(())),
                    state => anyhow::bail!("{operation} Job {job} in {env}: {state}"),
                }
            },
        )
        .await?;
    }
    Ok(())
}

pub struct FixtureRelease {
    pub uid: String,
    pub digest: String,
    pub revision: String,
}

pub async fn fixture_release(env: &Env) -> anyhow::Result<FixtureRelease> {
    let owners = app_objects(env, "WorkloadDaemonSet", "workloaddaemonsets", FIXTURE).await?;
    let [owner] = <[_; 1]>::try_from(owners)
        .map_err(|_| anyhow::anyhow!("expected the fixture WorkloadDaemonSet"))?;
    let mut annotations = owner.metadata.annotations.context("fixture annotations")?;
    Ok(FixtureRelease {
        uid: owner
            .metadata
            .uid
            .context("fixture WorkloadDaemonSet UID")?,
        digest: annotations
            .remove(PACKAGE_DIGEST_ANNOTATION)
            .context("fixture release digest")?,
        revision: annotations
            .remove(RELEASE_REVISION_ANNOTATION)
            .context("fixture Helm revision")?,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Version {
    One,
    Two,
}

#[derive(Debug)]
pub struct Call {
    pub time: Duration,
    pub status: Option<StatusCode>,
    pub result: anyhow::Result<Version>,
}

pub async fn widget_version(routes: &Routes, widget: &str, start: Instant) -> Call {
    let time = start.elapsed();
    let mut status = None;
    let result = async {
        let mut url = url::Url::parse(&format!("{}/widget/list", routes.endpoint))
            .context("parse widget list URL")?;
        url.query_pairs_mut().append_pair("selector", "{}");
        // Keep the status even if the body cannot be read within the call deadline.
        let response = routes
            .client
            .request(hyper::Method::GET, url.as_str())
            .header("Host", &routes.host)
            .bearer_auth(&routes.bearer)
            .send()
            .await
            .context("send widget list request")?;
        status = Some(response.status());
        ensure!(
            response.status() == StatusCode::OK,
            "unexpected HTTP status"
        );
        let bytes = super::response_body(response)
            .await
            .context("read widget list body")?;
        let answer: Value = serde_json::from_slice(&bytes).context("decode widget list body")?;
        let Some([element]) = answer.as_array().map(Vec::as_slice) else {
            anyhow::bail!("invalid widget list answer: {answer}");
        };
        let rows = element["value"]["rows"]
            .as_array()
            .with_context(|| format!("widget list has no rows: {answer}"))?;
        let mut matching = rows.iter().filter(|row| row["id"] == widget);
        let row = matching
            .next()
            .with_context(|| format!("widget {widget} is missing: {answer}"))?;
        ensure!(
            matching.next().is_none(),
            "widget {widget} occurs twice: {answer}"
        );
        match row["code"].as_str() {
            Some("standard") => Ok(Version::One),
            Some("priority") => Ok(Version::Two),
            _ => anyhow::bail!("widget {widget} has invalid code: {row}"),
        }
    }
    .await;
    Call {
        time,
        status,
        result,
    }
}

pub async fn require_version(
    routes: &Routes,
    widget: &str,
    version: Version,
) -> anyhow::Result<()> {
    let start = Instant::now();
    let last_call = std::cell::Cell::new(None);
    let waiting = format!("fixture {version:?} answers through web");
    until(OBSERVE_DEADLINE, &waiting, || async {
        let call = widget_version(routes, widget, start).await;
        if call.result.as_ref().is_ok_and(|found| *found == version) {
            return Ok(Some(()));
        }
        last_call.set(Some(call));
        Ok(None)
    })
    .await
    .with_context(|| format!("{waiting}, last call: {:?}", last_call.into_inner()))
}

pub async fn captured_widget(app: &App, code: &str) -> anyhow::Result<String> {
    within(OBSERVE_DEADLINE, "capture the widget insert", async {
        let (_forward, messages) = capture_messages(&app.env).await?;
        let widget = create_widget_with_code(&app.routes, code).await?;
        require_widget_event(messages, &widget, Op::Insert).await?;
        Ok(widget)
    })
    .await
}

pub async fn require_widget_event(
    mut messages: async_nats::jetstream::consumer::pull::Stream,
    widget: &str,
    op: Op,
) -> anyhow::Result<()> {
    while let Some(message) = messages.next().await {
        let SourceEvent::Cdc(event) = SourceEvent::decode(&message?.payload)?;
        if event.op == op
            && event
                .new
                .as_ref()
                .and_then(|row| row.get("id"))
                .and_then(Value::as_str)
                == Some(widget)
        {
            ensure!(event.key["id"] == widget, "widget key mismatch");
            return Ok(());
        }
    }
    anyhow::bail!("the stream ended before the CDC reader published widget {widget}")
}

pub async fn create_widget_with_code(routes: &Routes, code: &str) -> anyhow::Result<String> {
    let id = uuid::Uuid::now_v7().to_string();
    let created = within(
        CALL_DEADLINE,
        "create the fixture widget",
        routes.create(&id, &id, &id, code),
    )
    .await?;
    ensure!(
        created["value"]["id"] == id,
        "creating widget {id} answered {created}"
    );
    Ok(id)
}

pub async fn within<T>(
    deadline: Duration,
    action: &str,
    future: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    timeout(deadline, future)
        .await
        .with_context(|| format!("{action} within {deadline:?}"))?
        .with_context(|| action.to_owned())
}
