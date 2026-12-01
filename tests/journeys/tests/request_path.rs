//! Session identity on pooled connections.

mod common;

use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::host::{FIXTURE, fixture};
use common::request;
use common::{App, Routes};
use serde_json::json;
use wamn_http_client::HttpClient;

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
