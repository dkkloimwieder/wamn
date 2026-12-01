//! The workflow behaviour that exists today, through `wamn workflow author|enable|run`.
//!
//! The graphs are written by hand and call the application's own exports: the cloud
//! deploy offers no palette sibling, so no graph maps an entry's output (Epic 15 C16, G3).

mod common;

use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::host::{FIXTURE as APP, FIXTURE_PACKAGE, fixture};
use common::request;
use common::{App, fixture_operation_tokens};
use serde_json::{Value, json};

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
        let mut command = self.app.env.org.command();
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
            .bearer_auth(&self.app.env.org.token)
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

common::journey! {
    /// W1 to W5: a Request graph that reads runs inline, one that writes runs durably, Run
    /// now admits a run, a minute Schedule admits a run, and a Data change admits a run.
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
        // The Schedule and Data change entries give an entry output that no operation
        // export accepts, so their calls refuse; the contract is the admitted run.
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
        let change =
            json!({"data-change": {"package": FIXTURE_PACKAGE, "entity": "counter", "ops": ["insert"]}});
        workflows
            .enable(&graph("change", &change, issue_token.as_str(), false), Some("admin"))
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
            "W1 answers its read: {status} {body}"
        );
        let rows = runs(&mut database, "inline").await?;
        ensure!(
            rows.is_empty(),
            "W1 runs inline and writes no run row: {rows:?}"
        );

        let (status, body) = workflows.request("/durable", &issue("w2")).await?;
        ensure!(
            status == 200 && body[0]["value"]["bare"].is_string(),
            "W2 answers the command's result: {status} {body}"
        );
        let rows = runs(&mut database, "durable").await?;
        ensure!(
            rows.iter()
                .map(|(source, _)| source.as_str())
                .eq(["request"]),
            "W2 runs durably with one request run row: {rows:?}"
        );

        let input = workflows.file("run-now.json", &issue("w3"))?;
        let run = workflows
            .wamn(&[
                "run",
                "--workflow-id",
                "durable",
                "--run-as",
                "admin",
                "--idempotency-key",
                "w3",
                "--input",
                &input,
            ])
            .await?;
        let run = run.trim();
        let (source, status) = request::until(RUN_DEADLINE, &format!("W3 run {run} ends"), async || {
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
            "W3 run {run}: {source} {status}"
        );

        let key = format!("w5-{}", uuid::Uuid::new_v4().simple());
        app
            .routes
            .post(
                "/counter/create",
                json!({"request_id": key, "idempotency_key": key, "label": key}),
            )
            .await?;
        for (id, source, deadline) in [
            ("change", "data_change", RUN_DEADLINE),
            ("minute", "schedule", SCHEDULE_DEADLINE),
        ] {
            request::until(deadline, &format!("{id} admits a {source} run"), async || {
                Ok(runs(&mut database, id)
                    .await?
                    .iter()
                    .any(|(found, _)| found == source)
                    .then_some(()))
            }).await?;
        }
        Ok(())
    }
}
