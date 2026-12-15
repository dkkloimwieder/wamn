//! Load the Inventory MVP planning example into a deployed issue tracker.

use std::collections::BTreeMap;

use anyhow::{Context as _, ensure};
use clap::Args as ClapArgs;
use hyper::Method;
use serde_json::{Value, json};
use wamn_routes::{read_query::encode_read_query, route_path};

use crate::example_data::{App, app_url, example_request_id};

const REQUEST_NAMESPACE: &str = "wamn-tracker-example-data";
const EXAMPLE: &str = include_str!("../../packages/apps/wamn_issue_tracker/example-data.json");

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    /// Application API base URL, including /<project>/<app>/api.
    #[arg(long)]
    app_url: String,
}

pub(crate) async fn run(args: &Args) -> anyhow::Result<()> {
    let url = app_url(&args.app_url)?;
    let token = std::env::var("WAMN_TOKEN")
        .map_err(|_| anyhow::anyhow!("set WAMN_TOKEN to an access token for the issue tracker"))?;
    ensure!(!token.trim().is_empty(), "WAMN_TOKEN is empty");
    let app = App::new(&url)?;
    let types = app.lookups("issue_type").await?;
    let statuses = app.lookups("issue_status").await?;
    let ready = statuses.get("ready").context("missing ready status")?;

    let example: Value = serde_json::from_str(EXAMPLE).context("read tracker example data")?;
    let issues = rows(&example, "issues")?;
    let mut opened = BTreeMap::new();
    for record in issues {
        let key = text(record, "key")?;
        let title = text(record, "title")?;
        let type_id = types
            .get(text(record, "type")?)
            .context("example issue type")?;
        let parent = record["parent"]
            .as_str()
            .map(|parent| {
                id(opened
                    .get(parent)
                    .with_context(|| format!("example parent {parent}"))?)
            })
            .transpose()?;
        let issue = app.command("open", &[key], json!({
            "title": title, "type_id": type_id, "parent_id": parent, "app": example["app"],
            "description": record["description"], "acceptance_criteria": record["acceptance_criteria"],
        })).await.with_context(|| format!("open {title}"))?;
        opened.insert(key, issue);
    }

    for record in rows(&example, "documents")? {
        let path = route_path("", "document", "create");
        let title = text(record, "title")?;
        let fixture_id = text(record, "id")?;
        let key = example_request_id(REQUEST_NAMESPACE, app.url(), &path, &[fixture_id]);
        let document = app
            .call(
                Method::POST,
                &path,
                Some(json!({
                    "request_id": key, "idempotency_key": key, "id": fixture_id,
                    "title": title, "body": record["body"],
                })),
            )
            .await?;
        let document_id = id(&document)?;
        for issue in rows(record, "issues")? {
            let issue = issue.as_str().context("example document link")?;
            let issue_id = id(opened
                .get(issue)
                .with_context(|| format!("example issue {issue}"))?)?;
            app.command(
                "link-document",
                &[issue_id, document_id],
                json!({
                    "issue_id": issue_id, "document_id": document_id,
                }),
            )
            .await?;
        }
    }

    for (prerequisite, dependents) in example["blocks"]
        .as_object()
        .context("example dependencies")?
    {
        let prerequisite = id(opened
            .get(prerequisite.as_str())
            .context("example prerequisite")?)?;
        for dependent in dependents.as_array().context("example dependents")? {
            let dependent = dependent.as_str().context("example dependent key")?;
            let dependent = id(opened.get(dependent).context("example dependent")?)?;
            app.command(
                "add-dependency",
                &[prerequisite, dependent],
                json!({
                    "blocker_id": prerequisite, "blocked_id": dependent,
                }),
            )
            .await?;
        }
    }
    for record in issues.iter().filter(|record| record["ready"] == true) {
        let issue = &opened[text(record, "key")?];
        let issue_id = id(issue)?;
        app.command(
            "status-change",
            &[issue_id, "ready"],
            json!({
                "id": issue_id, "expected_row_version": issue["row_version"], "status_id": ready,
            }),
        )
        .await?;
    }
    let milestone = issues
        .iter()
        .find(|record| record["key"] == "milestone")
        .context("example milestone")?;
    println!(
        "Loaded {} ({})",
        text(milestone, "title")?,
        text(&opened["milestone"], "number")?
    );
    Ok(())
}

fn id(record: &Value) -> anyhow::Result<&str> {
    record["id"]
        .as_str()
        .context("the route did not return an ID")
}

fn text<'a>(record: &'a Value, field: &str) -> anyhow::Result<&'a str> {
    record[field]
        .as_str()
        .with_context(|| format!("missing example {field}"))
}

fn rows<'a>(record: &'a Value, field: &str) -> anyhow::Result<&'a [Value]> {
    record[field]
        .as_array()
        .map(Vec::as_slice)
        .with_context(|| format!("missing example {field}"))
}

impl App<'_> {
    async fn command(
        &self,
        action: &str,
        record: &[&str],
        mut fields: Value,
    ) -> anyhow::Result<Value> {
        let path = route_path("", "issue", action);
        let key = example_request_id(REQUEST_NAMESPACE, self.url(), &path, record);
        fields["idempotency_key"] = json!(key);
        self.call(
            Method::POST,
            &path,
            Some(json!({"request_id": key, "value": fields})),
        )
        .await
    }

    async fn lookups(&self, model: &str) -> anyhow::Result<BTreeMap<String, Value>> {
        let route = route_path("", model, "query");
        let mut path = route.clone();
        let mut ids = BTreeMap::new();
        loop {
            let mut page = self.call(Method::GET, &path, None).await?;
            for row in page["item"]
                .as_array_mut()
                .with_context(|| format!("read {model} rows"))?
            {
                let Value::String(code) = row["code"].take() else {
                    anyhow::bail!("{model} row has no code");
                };
                let id = row["id"].take();
                ensure!(!id.is_null(), "{model} {code} has no ID");
                ids.insert(code, id);
            }
            let Some(cursor) = page["next_cursor"].as_str() else {
                return Ok(ids);
            };
            let query = encode_read_query(&serde_json::Map::from_iter([(
                "cursor".into(),
                json!(cursor),
            )]));
            path = format!("{route}?{query}");
        }
    }
}
