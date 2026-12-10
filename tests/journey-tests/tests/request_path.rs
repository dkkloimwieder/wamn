//! Session identity on pooled connections.

mod common;

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::failure::check_saved_traces;
use common::host::{FIXTURE, fixture};
use common::request;
use common::{App, Routes};
use hyper::{Method, StatusCode, header};
use serde_json::{Value, json};
use wamn_env::app_chart::plan::workload_name;
use wamn_http_client::HttpClient;
use wamn_registry::{name, resource_names::app_release_name};

common::journey! {
    /// After the host pod restarts, the first read parses its statements cold and answers.
    /// Concurrent writes carry each caller's identity on the host's pooled connections.
    /// The history rows record each operation and caller. The numbered labels record each caller.
    async fn each_session_carries_its_own_identity() -> anyhow::Result<()> {
        let app = App::prepare(&fixture(), FIXTURE).await?;
        let client = &app.env.org.cluster.client;
        let env = &app.env;

        let old = request::delete_host(client, env, Some(0)).await?;
        request::wait_host_restarted(client, env, &old).await?;
        let (status, answer) = request::read(&app.routes, "/widget/list", &json!({})).await?;
        ensure!(
            status == 200,
            "the first read after a restart answers {status}: {answer}"
        );

        // `widget.code` is unique and takes two values, so the concurrent writes create
        // counters, which keep a history, and numbered labels, which carry actor stamps.
        let (second, bearer) = request::caller(&env.org, &env.triple, &env.file, "second", "second").await?;
        let other = Routes {
            endpoint: app.routes.endpoint.clone(),
            host: app.routes.host.clone(),
            bearer,
            client: HttpClient::builder(Duration::from_secs(60))
                .build()?,
        };
        let callers = [
            (app.caller().to_string(), &app.routes),
            (second.to_string(), &other),
        ];
        let calls = callers.iter().flat_map(|(caller, routes)| {
            (0..20).map(move |index| async move {
                let key = format!("{caller}-{index}");
                let (path, element) = if index % 2 == 0 {
                    (
                        "/counter/create",
                        json!({"request_id": key, "idempotency_key": key, "label": key}),
                    )
                } else {
                    let id = uuid::Uuid::now_v7().to_string();
                    (
                        "/numbered_label/create",
                        json!({"request_id": key, "idempotency_key": key, "id": id, "stock_id": "s"}),
                    )
                };
                let answer = routes.post(path, element).await?;
                let id = &answer["value"]["id"];
                let id = id
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| id.as_i64().map(|id| id.to_string()))
                    .with_context(|| format!("{path} answers an id: {answer}"))?;
                anyhow::Ok((path, id, caller))
            })
        });
        let written = futures_util::future::try_join_all(calls).await?;

        let mut database = env.observe().await?;
        for (path, id, caller) in &written {
            if *path == "/counter/create" {
                let (operation, changed_by): (String, String) = sqlx::query_as(
                    "SELECT operation, changed_by::text FROM inventory.counter_history \
                     WHERE type = 'insert' AND row_key = jsonb_build_object('id', $1::bigint)",
                )
                .bind(id.parse::<i64>()?)
                .fetch_one(&mut database.connection)
                .await?;
                ensure!(
                    operation.starts_with("platform-fixture:counter/create") && changed_by == **caller,
                    "counter {id} of {caller} logs {operation} by {changed_by}"
                );
            } else {
                let (created_by, updated_by): (String, String) = sqlx::query_as(
                    "SELECT created_by::text, updated_by::text FROM inventory.numbered_label \
                     WHERE id = $1::uuid",
                )
                .bind(id)
                .fetch_one(&mut database.connection)
                .await?;
                ensure!(
                    created_by == **caller && updated_by == **caller,
                    "numbered label {id} of {caller} is stamped {created_by} and {updated_by}"
                );
            }
        }
        Ok(())
    }
}

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_RESULTS",
    async fn list_etags_follow_wal_changes() -> anyhow::Result<()> {
        const POSITION: &str = "SELECT pg_catalog.pg_current_wal_lsn()::text";
        let app = App::prepare(&fixture(), FIXTURE).await?;
        let routes = &app.routes;
        let triple = &app.env.triple;
        let release = app_release_name(&triple.org, &triple.project, &triple.env, &FIXTURE.parse()?);
        let host = name::service_host(&workload_name(&release), &app.env.namespace());
        check_saved_traces(move |file| check_list_trace(file, &host))?;

        let mut observer = app.env.observe().await?;
        let mut list_url = url::Url::parse(&format!("{}/widget/list", routes.endpoint))?;
        list_url.query_pairs_mut().append_pair("selector", "{}");
        let read_list = async || -> anyhow::Result<(header::HeaderValue, Vec<Value>)> {
            let response = routes.client.request(Method::GET, list_url.as_str())
                .header(header::HOST, &routes.host)
                .bearer_auth(&routes.bearer)
                .send()
                .await?;
            ensure!(response.status() == StatusCode::OK, "the list request failed");
            let etag = response.headers().get(header::ETAG)
                .context("the list returned no ETag")?.clone();
            let mut answer: Value = serde_json::from_slice(&common::response_body(response).await?)?;
            let Some([element]) = answer.as_array_mut().map(Vec::as_mut_slice) else {
                anyhow::bail!("the list did not return one result");
            };
            let Value::Array(rows) = element["value"]["rows"].take() else {
                anyhow::bail!("the widget list did not return rows");
            };
            Ok((etag, rows))
        };

        let stable = request::until_with_interval(
            Duration::from_secs(10),
            Duration::from_millis(50),
            "two list responses with no intervening WAL writes",
            async || {
                let before: String = sqlx::query_scalar(POSITION)
                    .fetch_one(&mut observer.connection).await?;
                let (first, _) = read_list().await?;
                let (second, _) = read_list().await?;
                let after: String = sqlx::query_scalar(POSITION)
                    .fetch_one(&mut observer.connection).await?;
                // Retry only when the observer sees background WAL activity.
                if before != after {
                    return Ok(None);
                }
                ensure!(first == second, "the list ETag changed while WAL stayed the same");
                Ok(Some(second))
            },
        ).await?;

        let id = uuid::Uuid::now_v7().to_string();
        let created = routes.create(&id, &id, &id, "standard").await?;
        ensure!(created.get("value").is_some(), "the widget write failed");
        let (etag, rows) = read_list().await?;
        ensure!(
            rows.iter().any(|row| row["id"].as_str() == Some(id.as_str())),
            "the list missed the created widget"
        );
        ensure!(stable != etag, "the list ETag stayed the same after a write");
        Ok(())
    }
}

fn check_list_trace(file: &Path, host: &str) -> anyhow::Result<()> {
    let mut list_traces = BTreeSet::new();
    let mut statements = BTreeSet::new();
    let mut setups = BTreeSet::new();
    let mut lookups = BTreeSet::new();
    for line in BufReader::new(File::open(file)?).lines() {
        let batch: Value = serde_json::from_str(&line?).context("decode a captured trace batch")?;
        let spans = batch["resourceSpans"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|resource| resource["scopeSpans"].as_array().into_iter().flatten())
            .flat_map(|scope| scope["spans"].as_array().into_iter().flatten());
        for span in spans {
            let Some(id) = span["traceId"].as_str() else {
                continue;
            };
            match span["name"].as_str() {
                Some("wamn.postgres") => {
                    statements.insert(id.to_owned());
                }
                Some("wamn.postgres.bind_identity") => {
                    setups.insert(id.to_owned());
                }
                Some("wamn.postgres.wal_position") => {
                    lookups.insert(id.to_owned());
                }
                Some("GET") => {
                    let attribute = |key| {
                        span["attributes"]
                            .as_array()?
                            .iter()
                            .find(|attribute| attribute["key"].as_str() == Some(key))
                            .map(|attribute| &attribute["value"])
                    };
                    if attribute("http.uri").and_then(|value| value["stringValue"].as_str())
                        == Some("/widget/list")
                        && attribute("http.host").and_then(|value| value["stringValue"].as_str())
                            == Some(host)
                        && attribute("http.response.status_code").is_some_and(|value| {
                            value["intValue"].as_u64() == Some(200)
                                || value["intValue"].as_str() == Some("200")
                        })
                    {
                        list_traces.insert(id.to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    ensure!(
        !list_traces.is_empty(),
        "no successful widget list trace was captured"
    );
    // The first statement carries the setup batch of a read.
    ensure!(
        list_traces.is_subset(&statements),
        "a widget list trace has no statement"
    );
    ensure!(
        list_traces.is_disjoint(&setups),
        "a widget list trace waits for its setup batch alone"
    );
    ensure!(
        list_traces.is_disjoint(&lookups),
        "a widget list trace contains a separate WAL lookup"
    );
    Ok(())
}
