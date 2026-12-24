//! Exercise workflows through `wamn workflow author|enable|run`.
//!
mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::cluster_support::{NATS, nats_replicas, nats_replicas_ready, nats_stateful_sets};
use common::host::{FIXTURE as APP, FIXTURE_PACKAGE, fixture, host_pods, ready};
use common::nats::{NATS_DEADLINE, members};
use common::request;
use common::{App, Env, PLATFORM, fixture_operation_tokens};
use futures_util::StreamExt as _;
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use kube::api::{DeleteParams, Preconditions};
use serde_json::{Value, json};
use wamn_event::{Op, SourceEvent};

/// A schedule each minute admits its first run within two minutes.
const SCHEDULE_DEADLINE: Duration = Duration::from_secs(150);
const RUN_DEADLINE: Duration = Duration::from_secs(120);

fn graph(id: &str, entry: &Value, export: &str, respond: bool) -> Value {
    let sibling = wamn_env::app_chart::plan::component_name(
        &FIXTURE_PACKAGE.parse().expect("fixture package name"),
        &"fixture".parse().expect("fixture component name"),
    );
    let mut nodes = json!({
        "entry": {"entry": entry},
        "call": {"call": {"sibling": sibling, "export": export}},
    });
    let mut edges = vec![json!({"from": "entry", "to": "call"})];
    if respond {
        nodes["done"] = json!({"response": {"status": 200}});
        edges.push(json!({"from": "call", "to": "done"}));
    }
    json!({"format-version": "0.3", "graph-id": id, "version": 1, "nodes": nodes, "edges": edges})
}

fn issue(key: &str) -> Value {
    json!([{"request_id": key, "value": {"idempotency_key": key, "batch_id": "w"}}])
}

struct Workflows<'a> {
    app: &'a App,
    scratch: tempfile::TempDir,
}

impl Workflows<'_> {
    /// Run one `wamn workflow` verb on the application host with the owner session: an
    /// API service cannot hold the admin role that workflow administration needs.
    async fn wamn(&self, args: &[&str]) -> anyhow::Result<String> {
        let mut command = self.app.env.org.command().await?;
        command
            .arg("workflow")
            .args(args)
            .args(["--app-url", &self.app.env.app_api_url(APP)?]);
        common::run(command).await
    }

    fn file(&self, name: &str, value: &Value) -> anyhow::Result<String> {
        let path = self.scratch.path().join(name);
        std::fs::write(&path, value.to_string())?;
        Ok(path.to_str().context("scratch path")?.to_owned())
    }

    /// Author a document's version 1 and enable it.
    async fn enable(&self, document: &Value, role: Option<&str>) -> anyhow::Result<()> {
        let id = document["graph-id"].as_str().context("graph id")?;
        let file = self.file(&format!("{id}.json"), document)?;
        let mut author = vec!["author", "--document", &file];
        if let Some(role) = role {
            author.extend(["--execution-role", role]);
        }
        self.wamn(&author).await?;
        self.wamn(&["enable", "--workflow-id", id, "--version", "1"])
            .await
            .map(drop)
    }

    /// POST a body to a Request workflow's path with the owner session, which holds the
    /// workflow's permission.
    async fn request(&self, path: &str, body: &Value) -> anyhow::Result<(u16, Value)> {
        let routes = &self.app.routes;
        let response = routes
            .client
            .post(format!("{}/flow{path}", routes.endpoint))
            .header("Host", &routes.host)
            .bearer_auth(self.app.env.org.token().await?)
            .json(body)
            .send()
            .await?;
        Ok((
            response.status().as_u16(),
            serde_json::from_slice(&common::response_body(response).await?)?,
        ))
    }
}

/// The run rows of one workflow, as (trigger source, status).
async fn runs(database: &mut common::Observed, id: &str) -> anyhow::Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT trigger_source, status FROM wamn_run.run WHERE graph_id = $1 ORDER BY created_at",
    )
    .bind(id)
    .fetch_all(&mut database.connection)
    .await?)
}

async fn tracked_counter(
    app: &App,
    database: &mut common::Observed,
    messages: &mut async_nats::jetstream::consumer::pull::Stream,
    op: Op,
) -> anyhow::Result<()> {
    let message = tokio::time::timeout(RUN_DEADLINE, messages.next())
        .await?
        .context("counter event stream ended")??;
    let SourceEvent::Cdc(event) = SourceEvent::decode(&message.payload)
        .map_err(|_| anyhow::anyhow!("invalid counter event"))?;
    ensure!(event.op == op, "unexpected counter operation");
    let (actor, source) = if op == Op::Insert {
        (app.caller(), Some(APP))
    } else {
        (&app.env.org.owner, None)
    };
    ensure!(
        event.actor.as_ref() == Some(actor)
            && event.app.as_ref().map(wamn_registry::AppName::as_str) == source,
        "unexpected counter event identity"
    );
    let triple = &app.env.triple;
    let id = wamn_event::msg_id(&triple.project, &triple.env, &event.identity);
    request::until(
        RUN_DEADLINE,
        "events.track records the counter change",
        async || {
            let rows: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM inventory.counter_event WHERE message_id = $1",
            )
            .bind(&id)
            .fetch_one(&mut database.connection)
            .await?;
            ensure!(rows <= 1, "duplicate counter event");
            Ok((rows == 1).then_some(()))
        },
    )
    .await
}

/// Publish one message through `route` and wait for the row that `events.receive` stores.
async fn received_topic(
    app: &App,
    database: &mut common::Observed,
    route: &str,
    mut value: Value,
) -> anyhow::Result<()> {
    let topic = format!("{FIXTURE_PACKAGE}.notice.journey");
    let body = uuid::Uuid::new_v4().to_string();
    value["topic"] = json!(topic);
    value["body"] = json!(body);
    let answer = app
        .routes
        .post(route, json!({"request_id": body, "value": value}))
        .await?;
    ensure!(answer.get("value").is_some(), "{route} answered {answer}");
    let source: (String, String) = request::until(
        RUN_DEADLINE,
        "events.receive stores the topic message",
        async || {
            Ok(
                sqlx::query_as("SELECT app, topic FROM inventory.topic_message WHERE body = $1")
                    .bind(&body)
                    .fetch_optional(&mut database.connection)
                    .await?,
            )
        },
    )
    .await?;
    ensure!(
        source == (APP.to_owned(), topic),
        "unexpected message source: {source:?}"
    );
    Ok(())
}

/// Each host pod UID and its container restart counts.
async fn host_restarts(env: &Env) -> anyhow::Result<BTreeMap<String, BTreeMap<String, i32>>> {
    let pods = host_pods(env).await?;
    ensure!(!pods.is_empty(), "the environment has no host pods");
    pods.into_iter()
        .map(|pod| {
            let uid = pod.metadata.uid.context("host pod UID")?;
            let status = pod.status.context("host pod status")?;
            let containers = status.container_statuses.context("host container statuses")?;
            let restarts = containers
                .into_iter()
                .chain(status.init_container_statuses.into_iter().flatten())
                .chain(status.ephemeral_container_statuses.into_iter().flatten())
                .map(|container| (container.name, container.restart_count))
                .collect();
            Ok((uid, restarts))
        })
        .collect()
}

async fn replace_nats_member(env: &Env) -> anyhow::Result<()> {
    let client = &env.org.cluster.client;
    let sets = nats_stateful_sets(client);
    let set = sets.get(NATS).await?;
    let replicas = nats_replicas(&set)?;
    request::until(NATS_DEADLINE, "all NATS members are Ready before replacement", async || {
        Ok(nats_replicas_ready(&sets.get(NATS).await?, replicas).then_some(()))
    })
    .await?;
    let pods = Api::<Pod>::namespaced(client.clone(), PLATFORM);
    let member = members(&pods, &set)
        .await?
        .into_iter()
        .find(ready)
        .context("no ready NATS member to replace")?;
    let name = member.metadata.name.context("NATS pod name")?;
    let uid = member.metadata.uid.context("NATS pod UID")?;
    pods.delete(
        &name,
        &DeleteParams {
            preconditions: Some(Preconditions {
                uid: Some(uid.clone()),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await?;
    request::until(NATS_DEADLINE, "the new NATS member and its peers are Ready", async || {
        let replaced = pods.get_opt(&name).await?.is_some_and(|pod| {
            pod.metadata.uid.as_deref().is_some_and(|new_uid| new_uid != uid) && ready(&pod)
        });
        Ok((replaced && nats_replicas_ready(&sets.get(NATS).await?, replicas)).then_some(()))
    })
    .await
}

common::journey! {
    /// After a NATS member is replaced, a durable web request and a data-change run
    /// complete while the same host containers keep running.
    async fn each_trigger_runs_its_workflow() -> anyhow::Result<()> {
        let source = fixture();
        let app = App::prepare(&source, APP).await?;
        let operation_token = fixture_operation_tokens(&source)?;
        let list = operation_token("widget.list")?;
        let issue_token = operation_token("number.issue")?;
        let workflows = Workflows {
            app: &app,
            scratch: tempfile::tempdir()?,
        };
        // The schedule proves admission. Its output does not match the export's input.
        workflows
            .enable(
                &graph(
                    "minute",
                    &json!({"schedule": {"cron": "* * * * *"}}),
                    issue_token.as_str(),
                    false,
                ),
                Some("admin"),
            )
            .await?;
        let change = json!({
            "format-version": "0.3",
            "graph-id": "change",
            "version": 1,
            "nodes": {
                "entry": {"entry": {"data-change": {
                    "package": FIXTURE_PACKAGE, "entity": "counter", "ops": ["insert"]
                }}}
            },
            "edges": []
        });
        workflows
            .enable(&change, Some("admin"))
            .await?;
        workflows
            .enable(
                &graph(
                    "inline",
                    &json!({"request": {"path": "/inline"}}),
                    list.as_str(),
                    true,
                ),
                None,
            )
            .await?;
        workflows
            .enable(
                &graph(
                    "durable",
                    &json!({"request": {"path": "/durable"}}),
                    issue_token.as_str(),
                    true,
                ),
                None,
            )
            .await?;
        let mut database = app.env.observe().await?;

        let (status, body) = workflows.request("/inline", &json!([{}])).await?;
        ensure!(
            status == 200 && body.is_array(),
            "the inline request returns its read result: {status} {body}"
        );
        let rows = runs(&mut database, "inline").await?;
        ensure!(
            rows.is_empty(),
            "the inline request writes no run row: {rows:?}"
        );

        let before = host_restarts(&app.env).await?;
        replace_nats_member(&app.env).await?;

        let (status, body) = workflows.request("/durable", &issue("durable-request")).await?;
        ensure!(
            status == 200 && body[0]["value"]["bare"].is_string(),
            "the durable request returns the command result: {status} {body}"
        );
        let rows = runs(&mut database, "durable").await?;
        ensure!(
            rows.iter()
                .map(|(source, _)| source.as_str())
                .eq(["request"]),
            "the durable request writes one run row: {rows:?}"
        );

        let manual_key = "manual-run";
        let input = workflows.file("run-now.json", &issue(manual_key))?;
        let run = workflows
            .wamn(&[
                "run",
                "--workflow-id",
                "durable",
                "--run-as",
                "admin",
                "--idempotency-key",
                manual_key,
                "--input",
                &input,
            ])
            .await?;
        let run = run.trim();
        let (source, status) = request::until(RUN_DEADLINE, &format!("manual run {run} ends"), async || {
            let row: Option<(String, String)> = sqlx::query_as(
                "SELECT trigger_source, status FROM wamn_run.run WHERE run_id::text = $1",
            )
            .bind(run)
            .fetch_optional(&mut database.connection)
            .await?;
            Ok(row.filter(|(_, status)| status != "running"))
        }).await?;
        ensure!(
            source == "manual" && status == "completed",
            "manual run {run}: {source} {status}"
        );

        let triple = &app.env.triple;
        let filter = wamn_event::filter_subject(
            &triple.org, &triple.project, &triple.env,
            &format!("{FIXTURE_PACKAGE}.wamn.cdc.counter.*").parse()?,
        );
        let (_forward, _, mut messages) = common::nats::capture_stream(&app.env, filter).await?;
        let key = format!("data-change-{}", uuid::Uuid::new_v4().simple());
        app
            .routes
            .post(
                "/counter/create",
                json!({"request_id": key, "idempotency_key": key, "label": key}),
            )
            .await?;
        request::until(RUN_DEADLINE, "the data-change run completes after NATS member replacement", async || {
            Ok(runs(&mut database, "change")
                .await?
                .iter()
                .any(|(source, status)| source == "data_change" && status == "completed")
                .then_some(()))
        }).await?;
        tracked_counter(&app, &mut database, &mut messages, Op::Insert).await?;

        common::inject_project_fault(&app.env, &format!(
            "BEGIN;
             SELECT set_config('wamn.principal_id', '{}', true),
                    set_config('wamn.operation', 'admin:counter-update', true);
             UPDATE inventory.counter SET label = 'updated' WHERE label = '{key}';
             COMMIT",
            app.env.org.owner,
        )).await.map_err(|_| anyhow::anyhow!("direct counter update failed"))?;
        tracked_counter(&app, &mut database, &mut messages, Op::Update).await?;

        let key = uuid::Uuid::new_v4().to_string();
        received_topic(
            &app,
            &mut database,
            "/notice/record",
            json!({"idempotency_key": key, "copies": 1}),
        )
        .await?;
        received_topic(&app, &mut database, "/notice/send", json!({})).await?;
        let after = host_restarts(&app.env).await?;
        ensure!(before == after, "host pod UIDs or restart counts changed: {before:?} to {after:?}");

        request::until(SCHEDULE_DEADLINE, "minute admits a schedule run", async || {
            Ok(runs(&mut database, "minute")
                .await?
                .iter()
                .any(|(source, _)| source == "schedule")
                .then_some(()))
        }).await?;
        Ok(())
    }
}
