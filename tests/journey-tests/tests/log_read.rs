//! Read uploaded guest events through org control.
mod common;

use anyhow::{Context as _, Result, ensure};
use common::{
    Env, Org, Routes,
    host::{self, FIXTURE},
    request::until,
};
use k8s_openapi::{
    api::core::v1::{ConfigMap, Pod, Secret},
    jiff::Timestamp,
};
use kube::{
    Api, ResourceExt as _,
    api::{AttachParams, DeleteParams, ListParams, LogParams, PostParams},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;
use uuid::Uuid;
use wamn_platform_install::install::{LOGS, LOGS_READER, READER_KEY};
use wamn_routes::{HostOperation, host_wire::PermissionListResult};

const SECOND: &str = "second";
const WAIT: Duration = Duration::from_secs(180);

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_RESULTS",
    async fn project_admin_reads_only_the_requested_app() -> anyhow::Result<()> {
        common::failure::capture_pod_logs(LOGS);
        let path = common::failure::result_path("log-read.json")?;
        let result = exercise().await;
        let outcome = if result.is_ok() { "pass" } else { "fail" };
        std::fs::write(path, serde_json::to_vec(&json!({"outcome": outcome}))?)?;
        result
    }
}

async fn exercise() -> Result<()> {
    let env = Org::create().await?.apply(FIXTURE).await?;
    let org = &env.org;
    host::control(org, "project.create", json!({"project":"beta"})).await?;
    host::reapply(&env, |file| {
        host::declare(file, SECOND);
        file["projects"]
            .as_array_mut()
            .expect("projects")
            .push(common::project_input("beta", json!({})));
    })
    .await?;
    for app in [FIXTURE, SECOND] {
        env.deploy(&host::fixture(), app).await?;
    }
    let (admin, token) = host::member(org, &format!("admin-{}@example.com", org.name)).await?;
    host::control(
        org,
        "project_admin.grant",
        json!({"project":env.triple.project,"env":env.triple.env,"principal_id":admin}),
    )
    .await?;
    let project = env.triple.project.as_str();
    let environment = env.triple.env.as_str();
    let (reader, reader_token) =
        host::member(org, &format!("reader-{}@example.com", org.name)).await?;
    let (member, other) = host::member(org, &format!("member-{}@example.com", org.name)).await?;
    for principal in [&reader, &member] {
        host::control(
            org,
            "member.grant",
            json!({"project":project, "env":environment, "principal_id":principal}),
        )
        .await?;
    }
    let log_read = host::control_route(HostOperation::LogRead.name())?;
    let role = "log-reader";
    let reader_id = reader.to_string();
    let role_command = async |verb: &str, args: &[&str]| {
        let mut command = org.command().await?;
        command
            .args([verb, "--project", project, "--env"])
            .arg(&env.file)
            .args(["--role", role])
            .args(args);
        common::cluster::run(command).await
    };
    role_command("create-role", &[]).await?;
    role_command("grant-permission", &["--operation", &log_read.reference]).await?;
    role_command("grant-role", &["--user-id", &reader_id]).await?;

    let permissions: PermissionListResult =
        serde_json::from_str(&role_command("list-permissions", &[]).await?)?;
    let entry = |reference: &str| {
        permissions
            .operations
            .iter()
            .find(|op| op.operation == reference)
            .with_context(|| format!("missing permission {reference}"))
    };
    ensure!(
        entry(&log_read.reference)?.selected,
        "log.read was not selected"
    );
    let create = common::fixture_operation_tokens(&host::fixture())?("widget.create")?;
    let apps = &entry(wamn_package::sealed_operation_reference(create.as_str()))?.apps;
    for app in [FIXTURE, SECOND] {
        ensure!(
            apps.iter().any(|name| name == app),
            "{app} missing from widget.create"
        );
    }

    let settings = Api::<ConfigMap>::namespaced(org.cluster.client.clone(), LOGS)
        .get("wamn-logs-environment")
        .await?
        .data
        .context("collector settings")?;
    let upload = settings
        .get("UPLOAD_TIMEOUT")
        .and_then(|s| s.strip_suffix('s'))
        .context("upload timeout in seconds")?
        .parse::<u64>()?;
    // Both apps share the project's unique widget codes.
    let manifest: Value = serde_json::from_slice(&common::compiled_manifest(&host::fixture())?)?;
    let mut codes = manifest["compiled_operations"]["widget.create"]["input"]["writable_fields"]
        .as_array()
        .context("widget.create fields")?
        .iter()
        .find(|field| field["field"] == "code")
        .and_then(|field| field["values"].as_array())
        .context("widget code values")?
        .iter()
        .filter_map(Value::as_str);
    let first_code = codes.next().context("first widget code")?;
    let second_code = codes
        .find(|&code| code != first_code)
        .context("distinct widget code")?;
    let start = (Timestamp::now() - Duration::from_secs(1)).to_string();
    let first = guest_event(&env, FIXTURE, first_code).await?;
    let second = guest_event(&env, SECOND, second_code).await?;
    let end = (Timestamp::now() + Duration::from_secs(1)).to_string();
    let lowest = "info";
    let limit = 1000;
    let query = json!({
        "project":project, "env":environment, "app":FIXTURE,
        "start":start, "end":end, "lowest":lowest, "row_limit":limit
    });
    // Observe the second event through its own read before checking isolation.
    let deadline = Duration::from_secs(upload) * 5;
    timeout(deadline, async {
        for (app, expected, bearer) in [
            (SECOND, &second, &token),
            (FIXTURE, &first, &token),
            (SECOND, &second, &reader_token),
            (FIXTURE, &first, &reader_token),
        ] {
            let mut read = tokio::process::Command::from(org.cluster.command());
            read.env("WAMN_CONTROL_URL", org.control_url())
                .env("WAMN_TOKEN", bearer)
                .args(["logs", "read", "--project", project, "--env", environment])
                .args(["--app", app, "--start", &start, "--end", &end])
                .args(["--lowest", lowest, "--row-limit", &limit.to_string()])
                .kill_on_drop(true);
            until(deadline, "guest event in logs read", async || {
                let output = read.output().await?;
                ensure!(output.status.success(), "logs read failed for {app}");
                let mut found = false;
                for row in serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Value>()
                {
                    let row = row?;
                    ensure!(row["app"] == app, "logs read returned another app");
                    let id = row["event_id"].as_str().context("event id")?;
                    ensure!(app != FIXTURE || id != second, "second guest event leaked");
                    found |= id == expected;
                }
                Ok(found.then_some(()))
            })
            .await?;
        }
        anyhow::Ok(())
    })
    .await
    .context("guest event upload")??;

    let refused = async |bearer: &str| {
        let response =
            host::control_response_as(org, HostOperation::LogRead.name(), query.clone(), bearer)
                .await?;
        ensure!(
            response.status() == hyper::StatusCode::FORBIDDEN,
            "unexpected log.read status {}",
            response.status()
        );
        anyhow::Ok(())
    };
    for project_admin in [false, true] {
        if project_admin {
            host::control(
                org,
                "project_admin.grant",
                json!({"project":"beta","env":environment,"principal_id":member}),
            )
            .await?;
        }
        refused(&other).await?;
    }
    role_command("revoke-role", &["--user-id", &reader_id]).await?;
    refused(&reader_token).await?;
    missing_key(org, &token, query).await
}

async fn guest_event(env: &Env, app: &str, code: &str) -> Result<String> {
    let (_, bearer) =
        common::prepare_caller(&env.org, &env.triple, &env.file, &host::fixture()).await?;
    let routes = Routes::for_app(env, app, bearer)?;
    let id = Uuid::now_v7().to_string();
    let widget = routes.create("create", &id, &id, code).await?;
    let batch = routes
        .record_batch(
            "batch",
            &Uuid::now_v7().to_string(),
            &[(widget["value"]["id"].as_str().context("widget id")?, "2")],
        )
        .await?;
    ensure!(batch.get("value").is_some(), "widget batch failed");
    // The fixture logs the line count. Use the host's unique event ID for correlation.
    let pods = Api::<Pod>::namespaced(env.org.cluster.client.clone(), &env.namespace());
    until(WAIT, "guest event ID", async || {
        for pod in host::host_pods(env).await? {
            let lines = pods
                .logs(
                    &pod.name_any(),
                    &LogParams {
                        container: Some("host".into()),
                        ..Default::default()
                    },
                )
                .await?;
            for row in lines
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            {
                if row["app"] == app
                    && row["origin"] == "guest"
                    && row["message"] == "Recording widget batch"
                {
                    return Ok(Some(
                        row["event_id"]
                            .as_str()
                            .context("guest event ID")?
                            .to_owned(),
                    ));
                }
            }
        }
        Ok(None)
    })
    .await
}

async fn missing_key(org: &Org, token: &str, query: Value) -> Result<()> {
    let client = &org.cluster.client;
    let pods = Api::<Pod>::namespaced(client.clone(), org.name.as_str());
    let name = wamn_registry::name::control_resource(&org.name);
    let pod = pods
        .list(&ListParams::default().labels(&format!("app.kubernetes.io/name={name}")))
        .await?
        .items
        .into_iter()
        .find(host::ready)
        .context("ready control pod")?
        .name_any();
    let wait_for_key = async |present: bool| {
        until(WAIT, "control reader key projection", async || {
            let state = common::cluster::exec(
                &pods,
                &pod,
                &AttachParams::default().container("control"),
                [
                    "sh",
                    "-c",
                    r#"if test -f "$1"; then echo present; else echo absent; fi"#,
                    "sh",
                    &format!("/etc/wamn/log-reader/{READER_KEY}"),
                ],
            )
            .await?;
            Ok((state.trim() == if present { "present" } else { "absent" }).then_some(()))
        })
        .await
    };
    wait_for_key(true).await?;
    let secrets = Api::<Secret>::namespaced(client.clone(), org.name.as_str());
    let mut saved = secrets
        .get(LOGS_READER)
        .await
        .map_err(|_| anyhow::anyhow!("read log reader Secret"))?;
    saved.metadata.resource_version = None;
    saved.metadata.uid = None;
    saved.metadata.managed_fields = None;
    saved.metadata.creation_timestamp = None;
    secrets
        .delete(LOGS_READER, &DeleteParams::default())
        .await
        .map_err(|_| anyhow::anyhow!("delete log reader Secret"))?;
    let result = async {
        wait_for_key(false).await?;
        let response =
            host::control_response_as(org, HostOperation::LogRead.name(), query, token).await?;
        ensure!(
            response.status() == hyper::StatusCode::OK,
            "missing key status {}",
            response.status()
        );
        let [answer]: [Value; 1] = serde_json::from_slice(&common::response_body(response).await?)?;
        ensure!(
            answer["error"]["code"] == "not_found"
                && answer["error"]["detail"]["field"] == "log_store",
            "expected a missing log store refusal"
        );
        anyhow::Ok(())
    }
    .await;
    secrets
        .create(&PostParams::default(), &saved)
        .await
        .map_err(|_| anyhow::anyhow!("restore log reader Secret"))?;
    wait_for_key(true).await?;
    result
}
