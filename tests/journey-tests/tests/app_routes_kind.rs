//! Route contracts through product deployment; SQL only observes results.

mod common;

use anyhow::Context as _;
use common::host::{FIXTURE, FIXTURE_PACKAGE};
use common::{App, Routes, fixture_operation_tokens};
use serde_json::{Value, json};
use sqlx::Row as _;
use wamn_package::sealed_operation_reference;
use wamn_routes::host_wire::{AppUserLookupResult, FileLookupResult};
use wamn_routes::{HostOperation, HostRouteSet};

common::journey! {
    async fn app_lookups_require_their_grants_and_show_inactive_users() -> anyhow::Result<()> {
        let source = common::request::fixture(FIXTURE_PACKAGE);
        let mut app = App::prepare_without_grant_cache(&source, FIXTURE).await?;
        let org = &app.env.org;
        let client = &org.cluster.client;
        let editor_email = format!("editor-{}@example.test", org.name);
        common::host::control(org, "user.invite", json!({
            "email": editor_email, "display_name": "Tracker Editor",
            "memberships": [{"project": app.env.triple.project, "env": app.env.triple.env}],
        })).await?;
        let (editor, invitation) = common::invitation(client, &editor_email).await?;
        app.routes.bearer = common::session(client, &org.name, &editor_email, &editor, &invitation)
            .await?.access_token;
        let editor_role = "tracker-editor";
        owner(&app, &["create-role", "--role", editor_role]).await?;
        owner(&app, &["grant-role", "--user-id", &editor.to_string(), "--role", editor_role]).await?;
        let paths = &app.routes;
        let [users, files] = [HostOperation::AppUserLookup, HostOperation::FileLookup].map(|operation| {
            HostRouteSet::App.attachments()
                .find(|(_, attachment)| attachment.route.operation == operation)
                .map(|(_, attachment)| attachment)
                .expect("the app lookup has an attachment")
        });
        let users_path = users.path().context("user lookup path")?;
        let files_path = files.path().context("file lookup path")?;
        let no_input = json!([{}]);
        let file_input = json!([{"ids": [uuid::Uuid::new_v4()]}]);
        for (path, input) in [(users_path, &no_input), (files_path, &file_input)] {
            let (status, _) = get(paths, path, input).await?;
            assert_eq!(status, 403, "{path} requires its grant");
        }
        owner(&app, &[
            "grant-permission", "--role", editor_role, "--operation", &users.reference,
        ]).await?;
        let (status, _) = get(paths, files_path, &file_input).await?;
        assert_eq!(status, 403, "the user lookup grant does not permit file lookup");

        let (email, display_name) = (format!("assignee-{}@example.test", org.name), "Available Assignee");
        let created = common::host::control(org, "user.create", json!({
            "email": email, "display_name": display_name,
        })).await?;
        let user_id = created["principal_id"].as_str().context("created user ID")?;
        common::host::control(org, "member.grant", json!({
            "principal_id": user_id, "project": app.env.triple.project, "env": app.env.triple.env,
        })).await?;
        for active in [true, false] {
            if !active {
                common::host::control(org, "user.deactivate", json!({"principal_id": user_id})).await?;
            }
            let (status, mut answer) = get(paths, users_path, &no_input).await?;
            assert_eq!(status, 200, "{answer}");
            let users: AppUserLookupResult = serde_json::from_value(answer[0]["value"].take())?;
            let user = users.users.iter()
                .find(|user| user.display_name.as_deref() == Some(display_name))
                .context("the granted caller can find the assignee by name")?;
            assert_eq!(user.id, user_id.parse::<uuid::Uuid>()?);
            assert_eq!(user.active, active);
        }
        owner(&app, &[
            "revoke-permission", "--role", editor_role, "--operation", &users.reference,
        ]).await?;
        owner(&app, &[
            "grant-permission", "--role", editor_role, "--operation", &files.reference,
        ]).await?;
        let (status, _) = get(paths, users_path, &no_input).await?;
        assert_eq!(status, 403, "the file lookup grant does not permit user lookup");
        let (status, mut answer) = get(paths, files_path, &file_input).await?;
        assert_eq!(status, 200, "{answer}");
        let files: FileLookupResult = serde_json::from_value(answer[0]["value"].take())?;
        assert!(files.files.is_empty());
        Ok(())
    }
}

common::journey! {
    /// An identical retry of `widget.record_batch` answers the recorded result. A retry
    /// with its lines in another order and its amounts spelled another way is an
    /// idempotency conflict, because the hash keeps the supplied spelling and line order
    /// (`docs/architecture/data-access.md`).
    async fn a_retry_with_reordered_lines_is_an_idempotency_conflict() -> anyhow::Result<()> {
        let source = common::request::fixture(FIXTURE_PACKAGE);
        let app = App::prepare(&source, FIXTURE).await?;
        let operation = fixture_operation_tokens(&source)?("widget.record_batch")?;
        let reference = sealed_operation_reference(operation.as_str());
        let routes = &app.routes;
        let mut database = app.env.observe().await?;

        let mut widgets = Vec::new();
        for (key, code) in [("w-1", "standard"), ("w-2", "priority")] {
            let created = routes
                .create(key, key, &uuid::Uuid::now_v7().to_string(), code)
                .await?;
            widgets.push(
                created["value"]["id"]
                    .as_str()
                    .with_context(|| format!("the create answers an id: {created}"))?
                    .to_owned(),
            );
        }
        let (first, second) = (widgets[0].as_str(), widgets[1].as_str());

        let recorded = routes
            .record_batch("b-1", "k-batch", &[(second, "1.50"), (first, "2")])
            .await?;
        anyhow::ensure!(
            recorded.get("value").is_some(),
            "the first batch records: {recorded}"
        );
        check_batch_log(&app).await?;
        let retry = routes
            .record_batch("b-2", "k-batch", &[(second, "1.50"), (first, "2")])
            .await?;
        anyhow::ensure!(
            retry == recorded,
            "an identical retry answers {recorded}, not {retry}"
        );
        let reordered = routes
            .record_batch("b-3", "k-batch", &[(first, "02"), (second, "01.50")])
            .await?;
        anyhow::ensure!(
            reordered["error"]["code"] == "idempotency_conflict"
                && reordered["error"]["detail"]["field"] == "value.idempotency_key",
            "a reordered retry is an idempotency conflict: {reordered}"
        );
        let logged: i64 = sqlx::query(
            "SELECT count(*) FROM platform.write_log \
                  WHERE operation = $1 \
                    AND idempotency_key = 'k-batch'",
        )
        .bind(reference)
        .fetch_one(&mut database.connection)
        .await?
        .get(0);
        anyhow::ensure!(logged == 1, "one key logs one row, not {logged}");

        let element = |request_id: &str, key: &str, amount: &str| {
            json!({
                "request_id": request_id,
                "value": {
                    "idempotency_key": key,
                    "note": null,
                    "maker_id": null,
                    "expected_edit_version": "1",
                    "grade": "first",
                    "inspector_id": null,
                    "line": [{"widget_id": first, "amount": amount}],
                }
            })
        };
        let response = routes
            .client
            .post(format!("{}/widget/record_batch", routes.endpoint))
            .header("Host", &routes.host)
            .bearer_auth(&routes.bearer)
            .json(&json!([
                element("sibling-before", "sibling-before", "1"),
                element("refused-element", "refused-element", "-1"),
                element("sibling-after", "sibling-after", "2"),
            ]))
            .send()
            .await?;
        assert_eq!(response.status(), hyper::StatusCode::OK);
        let answer: Value = serde_json::from_slice(&common::response_body(response).await?)?;
        assert_eq!(answer.as_array().unwrap().len(), 3);
        for (index, request_id) in [(0, "sibling-before"), (2, "sibling-after")] {
            assert_eq!(answer[index]["request_id"], request_id);
            assert!(answer[index].get("value").is_some(), "{answer}");
        }
        assert_eq!(answer[1]["request_id"], "refused-element");
        assert_eq!(answer[1]["error"]["code"], "invalid_input");
        let committed: Vec<String> = sqlx::query(
            "SELECT idempotency_key FROM platform.write_log
             WHERE operation = $1
             AND idempotency_key IN ('sibling-before', 'refused-element', 'sibling-after')
             ORDER BY idempotency_key",
        )
        .bind(reference)
        .fetch_all(&mut database.connection)
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect();
        assert_eq!(committed, ["sibling-after", "sibling-before"]);

        Ok(())
    }
}

common::journey! {
    /// The entry refuses a query limit above the released maximum with an HTTP 400 pointer
    /// (`docs/architecture/execution.md`).
    async fn a_read_above_its_declared_maximum_is_refused() -> anyhow::Result<()> {
        let app = fixture(FIXTURE_PACKAGE, FIXTURE).await?;
        let paths = &app.routes;
        let load = json!([{"limit": 100_000}]);
        let (status, answer) = get(paths, "/widget_maker/query", &load).await?;
        anyhow::ensure!(
            status == 400 && answer["error"]["data"]["pointer"] == json!("/0/limit"),
            "the query's maximum refuses a load of 100,000 rows: {status} {answer}"
        );

        Ok(())
    }
}

async fn get(paths: &Routes, path: &str, body: &Value) -> anyhow::Result<(u16, Value)> {
    let input = body[0].as_object().context("read input")?;
    let mut url = url::Url::parse(&format!("{}{path}", paths.endpoint))?;
    url.query_pairs_mut()
        .extend_pairs(input.iter().map(|(name, value)| (name, value.to_string())));
    let response = paths
        .client
        .request(hyper::Method::GET, url.as_str())
        .header("Host", &paths.host)
        .bearer_auth(&paths.bearer)
        .send()
        .await?;
    Ok((
        response.status().as_u16(),
        serde_json::from_slice(&common::response_body(response).await?)?,
    ))
}

async fn fixture(package: &str, app: &str) -> anyhow::Result<App> {
    App::prepare(&common::request::fixture(package), app).await
}

common::journey! {
    /// Generated sequence bindings recover from an empty peek in a guest command.
    async fn a_command_numbers_without_a_record_and_with_a_key_map() -> anyhow::Result<()> {
        let app = fixture(FIXTURE_PACKAGE, FIXTURE).await?;
        let paths = &app.routes;
        for (index, batch, keyed) in [
            (1, "a", "B0001-001"),
            (2, "a", "B0001-002"),
            (3, "b", "B0002-001"),
        ] {
            let answer = post(
                paths,
                "/number/issue",
                &json!([{
                    "request_id": format!("number-{index}"),
                    "value": {"idempotency_key": format!("number-{index}"), "batch_id": batch},
                }]),
            )
            .await?;
            let bare_before = (index > 1).then(|| format!("L-{}", index - 1));
            let bare = format!("L-{index}");
            let gapless = format!("G-{index}");
            let observed = &answer[0]["value"];
            for (field, matches) in [
                ("records", observed["records"] == "0"),
                ("bare_before", observed["bare_before"] == json!(bare_before)),
                ("bare", observed["bare"] == bare),
                ("bare_peek", observed["bare_peek"] == bare),
                ("gapless", observed["gapless"] == gapless),
                ("gapless_peek", observed["gapless_peek"] == gapless),
                ("keyed", observed["keyed"] == keyed),
                ("keyed_peek", observed["keyed_peek"] == keyed),
            ] {
                anyhow::ensure!(matches, "number.issue iteration {index}: unexpected {field}");
            }
        }
        Ok(())
    }
}

common::journey! {
    /// An overlay with no field declarations inherits the numbered insert and actors.
    async fn an_overlay_insert_inherits_numbering_and_actor_stamps() -> anyhow::Result<()> {
        let app = fixture("platform_fixture_overlay", "platform-fixture-overlay").await?;
        let caller = app.caller().to_string();
        let paths = &app.routes;
        for (index, number) in [(1, "a-G0001"), (2, "a-G0002")] {
            let answer = post(paths, "/overlay/numbered_label/create", &json!([{
                "request_id": format!("overlay-{index}"), "id": uuid::Uuid::now_v7().to_string(), "idempotency_key": format!("overlay-{index}"), "stock_id": "a",
            }])).await?;
            let row = &answer[0]["value"];
            anyhow::ensure!(
                row["number"] == number && row["created_by"] == caller && row["updated_by"] == caller,
                "overlay {index} answers {number} stamped by {caller}: {answer}"
            );
        }
        Ok(())
    }
}

async fn post(paths: &Routes, path: &str, body: &Value) -> anyhow::Result<Value> {
    let response = paths
        .client
        .post(format!("{}{path}", paths.endpoint))
        .header("Host", &paths.host)
        .bearer_auth(&paths.bearer)
        .json(body)
        .send()
        .await?;
    let status = response.status();
    let answer = serde_json::from_slice(&common::response_body(response).await?)?;
    anyhow::ensure!(
        status == hyper::StatusCode::OK,
        "{path} answered {status}: {answer}"
    );
    Ok(answer)
}

common::journey! {
    async fn a_role_needs_the_list_permission_to_read_changes() -> anyhow::Result<()> {
        let app = fixture(FIXTURE_PACKAGE, FIXTURE).await?;
        let paths = &app.routes;
        let caller = app.caller().to_string();
        owner(&app, &["create-role", "--role", "reader"]).await?;
        owner(
            &app,
            &["grant-role", "--user-id", &caller, "--role", "reader"],
        )
        .await?;
        owner(
            &app,
            &[
                "revoke-role",
                "--user-id",
                &caller,
                "--role",
                "route-caller",
            ],
        )
        .await?;
        let path = "/widget/query";
        let (list, list_body) = get(paths, path, &json!([{}])).await?;
        let (changes, changes_body) = get(paths, path, &json!([{"changes": {"cursor": "d2lkZ2V0OjE"}}])).await?;
        anyhow::ensure!(
            list == 403 && changes == 403 && list_body == changes_body,
            "the list and its changes are refused alike: {list} {list_body} / {changes} {changes_body}"
        );
        Ok(())
    }
}

/// Run the role verb `args` on control with the org owner session, because
/// the role routes need `admin` and an API service cannot hold it.
async fn owner(app: &App, args: &[&str]) -> anyhow::Result<()> {
    let mut command = app.env.org.command().await?;
    command
        .args(args)
        .args(["--project", app.env.triple.project.as_str(), "--env"])
        .arg(&app.env.file);
    let output = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "wamn {args:?} failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

async fn check_batch_log(app: &App) -> anyhow::Result<()> {
    use k8s_openapi::api::core::v1::Pod;
    use kube::{Api, ResourceExt as _, api::LogParams};
    use std::time::Duration;

    let env = &app.env;
    let pods = Api::<Pod>::namespaced(env.org.cluster.client.clone(), &env.namespace());
    common::request::until(Duration::from_secs(30), "widget batch log", || async {
        let mut printed = false;
        let mut logged = false;
        for pod in common::host::host_pods(env).await? {
            let lines = pods.logs(&pod.name_any(), &LogParams::default()).await?;
            for line in lines.lines() {
                let Ok(event) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if event["audience"] != "application"
                    || event["org"] != env.triple.org.as_str()
                    || event["env"] != env.triple.env.as_str()
                    || event["project"] != env.triple.project.as_str()
                    || event["app"] != FIXTURE
                {
                    continue;
                }
                if event["origin"] == "stdout" && event["message"] == "widget batch printed" {
                    printed = true;
                }
                if event["origin"] == "guest" && event["message"] == "Recording widget batch" {
                    let fields: Value = serde_json::from_str(
                        event["fields_json"]
                            .as_str()
                            .context("missing developer fields")?,
                    )?;
                    if fields["widget_count"] == 2 && fields["action"] == "record_batch" {
                        logged = true;
                    }
                }
            }
        }
        Ok((printed && logged).then_some(()))
    })
    .await
}
