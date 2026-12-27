//! The Inventory MVP tracker example through deployed application routes.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::pin::pin;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::host::{control, member, reapply};
use common::request::{self, read, wamn};
use common::{Cluster, Env, Org, PLATFORM, Routes, fixture_operation_tokens, response_body, run};
use hyper::{Method, StatusCode, header};
use k8s_openapi::api::core::v1::ConfigMap;
use kube::Api;
use serde_json::{Value, json};
use sqlx::{Connection as _, PgConnection};
use tokio::time::timeout;
use uuid::Uuid;
use wamn_app::MAX_HOST_CALL_DURATION;
use wamn_package::sealed_operation_reference;
use wamn_registry::name;
use wamn_release::web_artifact::{artifact_output, content_type as artifact_content_type};
use wamn_routes::{HostOperation, HostRouteSet, route_path};

const PACKAGE: &str = "wamn_issue_tracker";
const APP: &str = "wamn-issue-tracker";
const STORE: &str = "tracker-files";
const STORE_SECRET: &str = "wamn-object-store";
const EXAMPLE: &str = include_str!("../../../packages/apps/wamn_issue_tracker/example-data.json");
const GRAPH_LOCK: &str =
    include_str!("../../../packages/apps/wamn_issue_tracker/command/issue/open/lock_graph.sql");
/// How long web can take to see the deployed app.
const INDEX_DEADLINE: Duration = Duration::from_secs(60);

common::journey! {
    async fn tracker_inventory_mvp_reaches_done() -> anyhow::Result<()> {
        let source = request::application(PACKAGE);
        let env = deploy_tracker(&source, true).await?;
        let routes = Routes::for_app(&env, APP, env.org.token().await?)?;
        let mount = name::app_mount(&env.triple.project, &APP.parse()?);
        let index_url = format!("http://{}{mount}index.html", env.org.cluster.outputs.web_address);
        let built_path = artifact_output(&source).join("dist/index.html");
        let built = std::fs::read_to_string(&built_path)
            .with_context(|| format!("read {} from wamn web build", built_path.display()))?;
        let mut parts = built.split("<!--wamn-app-base-->");
        let (Some(before), Some(after), None) = (parts.next(), parts.next(), parts.next()) else {
            anyhow::bail!("{} must contain exactly one app base marker", built_path.display());
        };
        let matches_index = |body: &[u8]| {
            body.len() >= before.len() + after.len()
                && body.starts_with(before.as_bytes())
                && body.ends_with(after.as_bytes())
        };
        let mut last_answer = None;
        let (index_status, content_type, served) = request::until(
            INDEX_DEADLINE,
            "web serves the built tracker index",
            async || {
                let index = routes.client.request(Method::GET, &index_url)
                    .header(header::HOST, &routes.host)
                    .send().await?;
                let index_status = index.status();
                let content_type = index.headers().get(header::CONTENT_TYPE).cloned();
                let served = response_body(index).await?;
                if index_status == StatusCode::OK && matches_index(&served) {
                    return Ok(Some((index_status, content_type, served)));
                }
                last_answer = Some(format!(
                    "{index_status}, Content-Type {content_type:?}, {} body bytes starting with {:?}",
                    served.len(),
                    String::from_utf8_lossy(&served[..served.len().min(256)]),
                ));
                Ok(None)
            },
        ).await.with_context(|| format!(
            "GET {index_url}, last answer: {}",
            last_answer.as_deref().unwrap_or("no complete response"),
        ))?;
        assert_eq!(index_status, StatusCode::OK, "tracker index.html");
        assert_eq!(
            content_type.as_ref(),
            Some(&header::HeaderValue::from_static(artifact_content_type("index.html")?)),
            "tracker index.html Content-Type",
        );
        assert!(
            matches_index(&served),
            "served tracker index.html differs from the built artifact outside the base marker",
        );

        let types = lookup_ids(&routes, "issue_type").await?;
        let statuses = lookup_ids(&routes, "issue_status").await?;
        let ready = &statuses["ready"];
        let done = &statuses["done"];

        let example: Value = serde_json::from_str(EXAMPLE).context("read tracker example data")?;
        let issue_records = rows(&example, "issues")?;
        let record = |key: &str| {
            issue_records.iter().find(|issue| issue["key"] == key)
                .with_context(|| format!("example issue {key}"))
        };

        // 1. Plan the work and order the adjustment tasks.
        let mut issues = BTreeMap::new();
        for draft in issue_records {
            let key = draft["key"].as_str().context("example issue key")?;
            if matches!(key, "implementation" | "bug") {
                continue;
            }
            let opened = open_example_issue(&routes, &example["app"], &types, &issues, draft).await?;
            issues.insert(key, opened);
        }
        let implementation = open_example_issue(
            &routes, &example["app"], &types, &issues, record("implementation")?,
        ).await?;
        issues.insert("implementation", implementation);
        for (key, field) in [("adjustment", "description"), ("implementation", "acceptance_criteria")] {
            let expected = &record(key)?[field];
            let issue = issues.get_mut(key).with_context(|| format!("opened {key}"))?;
            revise(&routes, "edit", issue, json!({(field): expected})).await?;
            let saved = read_value(&routes, "/issue/get", &json!({"id": issue["id"]})).await?;
            assert_eq!(saved[field], *expected);
            assert_eq!(saved["app"], example["app"]);
        }

        for document in rows(&example, "documents")? {
            let created = create(&routes, "document", json!({
                "id": document["id"], "title": document["title"], "body": document["body"],
            })).await?;
            let mut expected_issues = Vec::new();
            for issue in rows(document, "issues")? {
                let key = issue.as_str().context("example document link")?;
                let issue_id = &issues[key]["id"];
                command(&routes, "link-document", json!({"issue_id": issue_id, "document_id": created["id"]})).await?;
                expected_issues.push(issue_id);
            }
            let links = read_value(&routes, "/document/issues", &json!({"document_id": created["id"]})).await?;
            let mut linked_issues = row_ids(rows(&links, "rows")?)?;
            linked_issues.sort_unstable_by_key(|id| id.as_str());
            expected_issues.sort_unstable_by_key(|id| id.as_str());
            assert_eq!(linked_issues, expected_issues, "document {}", created["id"]);
        }
        let blocks = example["blocks"].as_object().context("example dependencies")?;
        let prerequisites = |key: &str| {
            blocks.iter().filter(|(_, dependents)| {
                dependents.as_array().is_some_and(|items| items.iter().any(|item| item == key))
            }).map(|(prerequisite, _)| prerequisite.as_str()).collect::<Vec<_>>()
        };
        for (prerequisite, dependents) in blocks.iter().filter(|(key, _)| key.as_str() != "bug") {
            for dependent in dependents.as_array().context("example dependents")? {
                let key = dependent.as_str().context("example dependent key")?;
                add_blocker(&routes, &issues[prerequisite.as_str()], &issues[key]).await?;
            }
        }
        for draft in issue_records.iter().filter(|draft| draft["ready"] == true) {
            let key = draft["key"].as_str().context("example issue key")?;
            if let Some(issue) = issues.get_mut(key) {
                status(&routes, issue, ready).await?;
            }
        }
        let adjustment = &issues["adjustment"];
        let implementation = &issues["implementation"];
        let verification = &issues["verification"];
        command(&routes, "reorder", json!({"id": implementation["id"], "before_id": verification["id"]})).await?;
        let children = issue_list(&routes, json!({"parent_id": adjustment["id"], "order": "manual"})).await?;
        let mut child_ids = row_ids(&children)?;
        assert!(
            child_ids.windows(2).any(|pair| pair == [&implementation["id"], &verification["id"]]),
            "implementation must come immediately before verification: {child_ids:?}",
        );
        let mut expected_children = issue_records.iter()
            .filter(|record| record["parent"] == "adjustment")
            .filter_map(|record| issues.get(record["key"].as_str()?))
            .map(|issue| &issue["id"])
            .collect::<Vec<_>>();
        child_ids.sort_unstable_by_key(|id| id.as_str());
        expected_children.sort_unstable_by_key(|id| id.as_str());
        assert_eq!(child_ids, expected_children);
        assert!(!listed(&routes, implementation, "ready_to_start").await?);
        assert!(listed(&routes, implementation, "blocked").await?);
        // Mark the adjustment feature ready after planning.
        status(&routes, issues.get_mut("adjustment").context("opened adjustment feature")?, ready).await?;

        // 2. Finish the prerequisite, start implementation, and send it to review.
        status(&routes, issues.get_mut("schema").context("opened schema task")?, done).await?;
        let implementation = issues.get_mut("implementation").context("opened implementation task")?;
        assert!(listed(&routes, implementation, "ready_to_start").await?);
        let email = format!("implementer-{}@example.test", env.org.name);
        let (implementer, token) = member(&env.org, &email).await?;
        grant_implementer(&env, &source, &implementer.to_string()).await?;
        let implementer_routes = Routes::for_app(&env, APP, token)?;
        let assignee = implementer.to_string();
        let list = fixture_operation_tokens(&source)?("issue.list")?;
        check_assignment_update(
            &env, &routes, &implementer_routes, implementation, &assignee,
            sealed_operation_reference(list.as_str()),
        ).await?;
        status(&implementer_routes, implementation, &statuses["in_progress"]).await?;
        let started = read_value(&routes, "/issue/get", &json!({"id": implementation["id"]})).await?;
        assert_eq!(started["status_id"], statuses["in_progress"]);
        let evidence = "Code: [Adjustment change](https://example.test/changes/adjustment). Tests: [Depletion run](https://example.test/tests/depletion).";
        let comment = create(&implementer_routes, "issue_comment", json!({
            "issue_id": implementation["id"], "body": evidence,
        })).await?;
        status(&implementer_routes, implementation, &statuses["review"]).await?;
        let reviewed = read_value(&routes, "/issue/get", &json!({"id": implementation["id"]})).await?;
        assert_eq!(reviewed["assignee_id"], assignee);
        assert_eq!(reviewed["status_id"], statuses["review"]);
        let comments = read_value(&routes, "/issue_comment/query", &json!({
            "filter": {"issue_id": [implementation["id"]]},
        })).await?;
        let saved = rows(&comments, "item")?.iter().find(|row| row["id"] == comment["id"])
            .context("review shows the implementation comment")?;
        assert_eq!(saved["body"], evidence);
        assert_eq!(saved["created_by"], assignee);

        // 3. Record the review defect and make it a verification blocker.
        let bug = open_example_issue(&routes, &example["app"], &types, &issues, record("bug")?).await?;
        for dependent in blocks["bug"].as_array().context("example bug dependents")? {
            let key = dependent.as_str().context("example dependent key")?;
            add_blocker(&routes, &bug, &issues[key]).await?;
        }
        issues.insert("bug", bug);
        let verification = &issues["verification"];
        let still_ready = read_value(&routes, "/issue/get", &json!({"id": verification["id"]})).await?;
        assert_eq!(still_ready["status_id"], *ready);
        let blockers = issue_list(&routes, json!({"blocks": verification["id"]})).await?;
        let mut blocker_ids = row_ids(&blockers)?;
        let mut expected_blockers = prerequisites("verification").into_iter()
            .map(|key| &issues[key]["id"]).collect::<Vec<_>>();
        blocker_ids.sort_unstable_by_key(|id| id.as_str());
        expected_blockers.sort_unstable_by_key(|id| id.as_str());
        assert_eq!(blocker_ids, expected_blockers);

        // 4. Attach a screenshot during review and download it as the implementer.
        let filename = "depletion.png";
        // A one-pixel PNG fixture for the screenshot transfer.
        let screenshot: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\
            \x00\x00\x00\x01\x08\x00\x00\x00\x00\x3a\x7e\x9b\x55\x00\x00\x00\x0aIDAT\
            \x78\x9c\x63\x68\x00\x00\x00\x82\x00\x81\x77\xcd\x72\xb6\x00\x00\x00\x00IEND\xae\x42\x60\x82";
        let upload_url = format!("{}/files?binding=files&name={filename}", routes.endpoint);
        let response = routes.client.post(upload_url)
            .header(header::HOST, &routes.host)
            .bearer_auth(&routes.bearer)
            .header(header::CONTENT_TYPE, "image/png")
            .body(screenshot)
            .send().await?;
        let upload_status = response.status();
        let body = response_body(response).await?;
        ensure!(
            upload_status == StatusCode::CREATED,
            "upload screenshot answered {upload_status}: {}",
            String::from_utf8_lossy(&body),
        );
        let uploaded: Value = serde_json::from_slice(&body)?;
        let file_id: Uuid = uploaded["file_id"].as_str().context("uploaded screenshot ID")?.parse()?;
        let issue_id = &issues["bug"]["id"];
        command(&routes, "attach-file", json!({"issue_id": issue_id, "file_id": file_id})).await?;
        let links = read_value(&implementer_routes, "/issue/file-list", &json!({"issue_id": issue_id})).await?;
        let attached = rows(&links, "rows")?.iter().map(|row| &row["file_id"]).collect::<Vec<_>>();
        assert_eq!(attached, [&json!(file_id)], "files attached to the bug");
        let lookup_path = file_route(HostOperation::FileLookup)?.path().context("file lookup path")?;
        let metadata = read_value(&implementer_routes, lookup_path, &json!({"ids": attached})).await?;
        let file = rows(&metadata, "files")?.iter().find(|file| file["id"] == json!(file_id))
            .context("screenshot metadata for the bug")?;
        assert_eq!(file["name"], filename);
        let download_url = format!("{}/files/{file_id}", implementer_routes.endpoint);
        let download = implementer_routes.client.request(Method::GET, download_url)
            .header(header::HOST, &implementer_routes.host)
            .bearer_auth(&implementer_routes.bearer)
            .send().await?;
        assert_eq!(download.status(), StatusCode::OK, "download screenshot {file_id}");
        assert_eq!(response_body(download).await?, screenshot, "downloaded screenshot bytes");

        // 5. Accept the fix, verification, each feature, and the milestone.
        status(&routes, issues.get_mut("implementation").context("opened implementation task")?, done).await?;
        assert!(listed(&routes, &issues["verification"], "blocked").await?);
        status(&routes, issues.get_mut("bug").context("opened bug")?, done).await?;
        let verification = issues.get_mut("verification").context("opened verification task")?;
        assert!(listed(&routes, verification, "ready_to_start").await?);
        status(&routes, verification, done).await?;
        let blockers = issue_list(&routes, json!({"blocks": issues["milestone"]["id"]})).await?;
        let mut blocker_ids = row_ids(&blockers)?;
        let mut milestone_prerequisites = prerequisites("milestone");
        let mut expected_blockers = milestone_prerequisites.iter()
            .map(|&key| &issues[key]["id"]).collect::<Vec<_>>();
        blocker_ids.sort_unstable_by_key(|id| id.as_str());
        expected_blockers.sort_unstable_by_key(|id| id.as_str());
        assert_eq!(blocker_ids, expected_blockers);
        let adjustment = &issues["adjustment"];
        let feature = issue_list(&routes, json!({"search": adjustment["number"]})).await?;
        let [feature] = feature.as_slice() else { anyhow::bail!("expected the adjustment feature") };
        assert_eq!(feature["status_code"], "ready");
        let children = issue_list(&routes, json!({
            "parent_id": adjustment["id"], "include_closed": true,
        })).await?;
        let mut child_statuses = children.iter()
            .map(|child| (&child["id"], &child["status_code"]))
            .collect::<Vec<_>>();
        let done_code = json!("done");
        let mut expected_children = issue_records.iter()
            .filter(|record| record["parent"] == "adjustment")
            .map(|record| {
                let key = record["key"].as_str().context("example issue key")?;
                Ok((&issues[key]["id"], &done_code))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        child_statuses.sort_unstable_by_key(|(id, _)| id.as_str());
        expected_children.sort_unstable_by_key(|(id, _)| id.as_str());
        assert_eq!(child_statuses, expected_children);
        assert_eq!(feature["done_child_count"], expected_children.len().to_string());
        status(&routes, issues.get_mut("adjustment").context("opened adjustment feature")?, done).await?;
        let remaining = issue_list(&routes, json!({"blocks": issues["milestone"]["id"]})).await?;
        milestone_prerequisites.retain(|&key| key != "adjustment");
        let mut remaining_ids = row_ids(&remaining)?;
        let mut expected_remaining = milestone_prerequisites.into_iter()
            .map(|key| &issues[key]["id"]).collect::<Vec<_>>();
        remaining_ids.sort_unstable_by_key(|id| id.as_str());
        expected_remaining.sort_unstable_by_key(|id| id.as_str());
        assert_eq!(remaining_ids, expected_remaining);
        assert!(!listed(&routes, &issues["milestone"], "ready_to_start").await?);
        status(&routes, issues.get_mut("opening").context("opened opening feature")?, done).await?;
        let milestone = issues.get_mut("milestone").context("opened milestone")?;
        assert!(listed(&routes, milestone, "ready_to_start").await?);
        status(&routes, milestone, done).await?;
        let accepted = read_value(&routes, "/issue/get", &json!({"id": milestone["id"]})).await?;
        assert_eq!(accepted["status_id"], *done);
        Ok(())
    }
}

common::journey! {
    async fn tracker_open_replays_and_reorders_serialize() -> anyhow::Result<()> {
        let source = request::application(PACKAGE);
        let env = deploy_tracker(&source, false).await?;
        let routes = Routes::for_app(&env, APP, env.org.token().await?)?;
        let mut database = env.observe().await?;
        let reader = &mut database.connection;
        let types = lookup_ids(&routes, "issue_type").await?;
        let task = &types["task"];
        let key = Uuid::new_v4().to_string();
        let request = || json!({"title": "Retry the open command", "type_id": task});
        let (earliest, repeated) = {
            let mut lock = reader.begin().await?;
            // Keep the first open inside its claimed transaction while the retry arrives.
            sqlx::query(GRAPH_LOCK).execute(&mut *lock).await?;
            let mut initial = pin!(command_with_key(&routes, "open", "first-open", &key, request()));
            let waiting = tokio::select! {
                answer = &mut initial => anyhow::bail!("initial open did not wait for the graph lock: {answer:?}"),
                observed = wait_for_graph_waiters(&mut lock, 1) => observed?,
            };
            let [opening_pid] = waiting.as_slice() else { anyhow::bail!("expected one waiting open") };
            let mut retry = pin!(command_with_key(&routes, "open", "retry-open", &key, request()));
            tokio::select! {
                answer = &mut initial => anyhow::bail!("initial open stopped waiting for the graph lock: {answer:?}"),
                answer = &mut retry => anyhow::bail!("retry did not wait for the first open: {answer:?}"),
                observed = wait_for_retry(&mut lock, *opening_pid) => observed?,
            }
            lock.commit().await?;
            tokio::try_join!(initial, retry)?
        };
        let earliest = value(earliest).context("initial open")?;
        let repeated = value(repeated).context("retried open")?;
        assert_eq!(repeated, earliest);
        let issue_id = |issue: &Value| -> anyhow::Result<Uuid> {
            Ok(issue["id"].as_str().context("issue ID")?.parse()?)
        };
        let stored: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM tracker.issue")
            .fetch_all(&mut *reader).await?;
        assert_eq!(stored, [issue_id(&earliest)?]);

        let middle = open(&routes, task, "Second issue").await?;
        let mut latest = open(&routes, task, "Third issue").await?;
        let [first, second] = race_graph_commands(reader, &routes, "reorder", [json!({
            "id": latest["id"], "before_id": earliest["id"],
        }), json!({
            "id": middle["id"], "before_id": earliest["id"],
        })]).await?;
        value(first).context("first reorder")?;
        value(second).context("second reorder")?;

        let ranks: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT id, position FROM tracker.issue_position ORDER BY position, id",
        ).fetch_all(&mut *reader).await?;
        let earliest_id = issue_id(&earliest)?;
        let middle_id = issue_id(&middle)?;
        let latest_id = issue_id(&latest)?;
        assert!(
            ranks == [(latest_id, 1), (middle_id, 2), (earliest_id, 3)]
                || ranks == [(middle_id, 1), (latest_id, 2), (earliest_id, 3)],
            "unexpected ranks after concurrent reorders: {ranks:?}",
        );
        let previous_revision = latest["row_version"].clone();
        revise(&routes, "edit", &mut latest, json!({"acceptance_criteria": "Revised criteria"})).await?;

        let stale = routes.post("/issue/edit", json!({
            "request_id": "stale-edit",
            "value": {
                "id": latest["id"], "expected_row_version": previous_revision,
                "acceptance_criteria": "Stale criteria", "idempotency_key": Uuid::new_v4().to_string(),
            },
        })).await?;
        assert_eq!(stale["error"]["code"], "stale_revision");
        assert_eq!(stale["error"]["detail"]["expected_row_version"], previous_revision);
        assert_eq!(stale["error"]["detail"]["observed_row_version"], latest["row_version"]);

        let accepted_relationship = |[first, second]: [Value; 2], error_code: &str| {
            let (accepted, refused, relationship) = if first.get("value").is_some() {
                (first, second, (earliest_id, middle_id))
            } else {
                (second, first, (middle_id, earliest_id))
            };
            value(accepted).context("one relationship commits")?;
            assert_eq!(refused["error"]["code"], error_code);
            Ok::<_, anyhow::Error>(relationship)
        };
        let reparents = race_graph_commands(reader, &routes, "edit", [json!({
            "id": earliest_id, "parent_id": middle_id, "expected_row_version": earliest["row_version"],
        }), json!({
            "id": middle_id, "parent_id": earliest_id, "expected_row_version": middle["row_version"],
        })]).await?;
        let parents: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT id, parent_id FROM tracker.issue WHERE parent_id IS NOT NULL",
        ).fetch_all(&mut *reader).await?;
        assert_eq!(parents, [accepted_relationship(reparents, "hierarchy_cycle")?]);

        let additions = race_graph_commands(reader, &routes, "add-dependency", [
            json!({"blocker_id": earliest_id, "blocked_id": middle_id}),
            json!({"blocker_id": middle_id, "blocked_id": earliest_id}),
        ]).await?;
        let dependencies: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT blocker_id, blocked_id FROM tracker.issue_dependency",
        ).fetch_all(&mut *reader).await?;
        assert_eq!(dependencies, [accepted_relationship(additions, "dependency_cycle")?]);
        Ok(())
    }
}

async fn race_graph_commands(
    reader: &mut PgConnection,
    routes: &Routes,
    action: &str,
    [first, second]: [Value; 2],
) -> anyhow::Result<[Value; 2]> {
    let mut lock = reader.begin().await?;
    // Hold the graph lock until both handlers wait for it in PostgreSQL.
    sqlx::query(GRAPH_LOCK).execute(&mut *lock).await?;
    let first_key = Uuid::new_v4().to_string();
    let mut first = pin!(command_with_key(
        routes, action, &first_key, &first_key, first
    ));
    tokio::select! {
        answer = &mut first => anyhow::bail!("first {action} did not wait for the graph lock: {answer:?}"),
        observed = wait_for_graph_waiters(&mut lock, 1) => { observed?; }
    }
    let second_key = Uuid::new_v4().to_string();
    let mut second = pin!(command_with_key(
        routes,
        action,
        &second_key,
        &second_key,
        second
    ));
    tokio::select! {
        answer = &mut first => anyhow::bail!("first {action} stopped waiting for the graph lock: {answer:?}"),
        answer = &mut second => anyhow::bail!("second {action} did not wait for the graph lock: {answer:?}"),
        observed = wait_for_graph_waiters(&mut lock, 2) => { observed?; }
    }
    lock.commit().await?;
    let (first, second) = tokio::try_join!(first, second)?;
    Ok([first, second])
}

async fn wait_for_graph_waiters(
    reader: &mut PgConnection,
    expected: usize,
) -> anyhow::Result<Vec<i32>> {
    request::until_with_interval(
        MAX_HOST_CALL_DURATION,
        Duration::from_millis(20),
        "tracker commands wait for the graph lock",
        async || {
            let waiting: Vec<i32> = sqlx::query_scalar(
                "SELECT waiting.pid
                 FROM pg_locks AS waiting
                 JOIN pg_locks AS held USING (locktype, database, classid, objid, objsubid)
                 WHERE held.pid = pg_backend_pid() AND held.granted
                   AND held.locktype = 'advisory' AND NOT waiting.granted",
            )
            .fetch_all(&mut *reader)
            .await?;
            Ok((waiting.len() == expected).then_some(waiting))
        },
    )
    .await
}

async fn wait_for_retry(reader: &mut PgConnection, opening_pid: i32) -> anyhow::Result<()> {
    request::until_with_interval(
        MAX_HOST_CALL_DURATION,
        Duration::from_millis(20),
        "retry waits for the first issue.open transaction",
        async || {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT FROM pg_locks AS waiting
                    WHERE waiting.locktype = 'transactionid' AND NOT waiting.granted
                      AND $1::integer = ANY(pg_blocking_pids(waiting.pid))
                )",
            )
            .bind(opening_pid)
            .fetch_one(&mut *reader)
            .await?;
            Ok(waiting.then_some(()))
        },
    )
    .await
}

async fn deploy_tracker(source: &Path, with_web: bool) -> anyhow::Result<Env> {
    let env = Org::create().await?.apply(APP).await?;
    let cluster = &env.org.cluster;
    let (access_key, secret_key) = tokio::try_join!(
        common::secret_key(&cluster.client, "hosts", STORE_SECRET, "access-key"),
        common::secret_key(&cluster.client, "hosts", STORE_SECRET, "secret-key"),
    )?;
    let access_key = std::str::from_utf8(&access_key)?;
    let secret_key = std::str::from_utf8(&secret_key)?;
    bind_files(&env, access_key, secret_key).await?;
    let web = if with_web {
        Some(upload_web(cluster, source, access_key, secret_key).await?)
    } else {
        None
    };
    reapply(&env, |file| {
        file["connections"] = json!({(STORE): {"version": 1}});
        let app = &mut file["projects"][0]["apps"][APP];
        app["connections"] = json!({"files": STORE});
        if let Some(web) = web {
            app["client"] = json!({"package": PACKAGE, "web": web});
        }
    })
    .await?;
    env.deploy(source, APP).await?;
    Ok(env)
}

async fn bind_files(env: &Env, access_key: &str, secret_key: &str) -> anyhow::Result<()> {
    let inputs = Api::<ConfigMap>::namespaced(env.org.cluster.client.clone(), PLATFORM)
        .get("wamn-org-inputs")
        .await
        .context("read wamn-org-inputs")?;
    let data = inputs.data.context("wamn-org-inputs has no data")?;
    let store: Value = serde_json::from_str(
        data.get("objectStore")
            .context("wamn-org-inputs has no objectStore")?,
    )
    .context("decode objectStore from wamn-org-inputs")?;
    let endpoint = store["origin"]
        .as_str()
        .context("objectStore in wamn-org-inputs has no origin")?;
    let request = tempfile::NamedTempFile::new()?;
    serde_json::to_writer(
        request.as_file(),
        &json!({
            "project": env.triple.project,
            "env": env.triple.env,
            "name": STORE,
            "integration_type": "s3",
            "auth_type": "s3",
            "parameters": {
                "endpoint": endpoint,
                "container": "wamn-files",
                "prefix": format!("{}/tracker/files", env.org.name),
            },
        }),
    )?;
    let credential = tempfile::NamedTempFile::new()?;
    serde_json::to_writer(
        credential.as_file(),
        &json!({"ACCESS_KEY_ID": access_key, "ACCESS_SECRET_KEY": secret_key}),
    )?;
    let mut write = env.org.command().await?;
    write
        .args(["connection", "write", "--file"])
        .arg(request.path())
        .arg("--credential-file")
        .arg(credential.path());
    run(write).await.map(drop)
}

async fn upload_web(
    cluster: &Cluster,
    source: &Path,
    access_key: &str,
    secret_key: &str,
) -> anyhow::Result<String> {
    let mut push = cluster.command();
    push.args(["web", "push", "--package"]).arg(source);
    let pushed = run(push)
        .await
        .context("push the tracker web artifact prepared by wamn web build")?;
    let digest = pushed
        .split_whitespace()
        .nth(1)
        .context("web push digest")?;
    let mut upload = cluster.command();
    upload
        .args([
            "web",
            "upload",
            "--bucket",
            "s3://wamn-web",
            "--web",
            digest,
        ])
        .env(
            "AWS_ENDPOINT",
            format!("http://{}", cluster.outputs.object_store_address),
        )
        .env("AWS_ALLOW_HTTP", "true")
        .env("AWS_ACCESS_KEY_ID", access_key)
        .env("AWS_SECRET_ACCESS_KEY", secret_key);
    run(upload).await?;
    Ok(digest.to_owned())
}

fn file_route(operation: HostOperation) -> anyhow::Result<&'static wamn_routes::HostAttachment> {
    HostRouteSet::App
        .attachments()
        .find(|(_, attachment)| attachment.route.operation == operation)
        .map(|(_, attachment)| attachment)
        .with_context(|| format!("no application route {}", operation.name()))
}

async fn wait_for_capture(env: &Env) -> anyhow::Result<()> {
    // The first updates subscription starts at new messages. Capture confirms
    // keepalives only after pending publishes finish. Take one fixed WAL position
    // so unrelated writes cannot move the target.
    let mut db = env.observe().await?;
    let target: String = sqlx::query_scalar("SELECT pg_current_wal_flush_lsn()::text")
        .fetch_one(&mut db.connection)
        .await?;
    timeout(Duration::from_secs(90), async {
        loop {
            let caught_up: bool = sqlx::query_scalar(
                "SELECT coalesce(confirmed_flush_lsn >= $1::text::pg_lsn, false)
             FROM pg_replication_slots JOIN pg_publication ON pubname = slot_name
             WHERE database = current_database() AND slot_type = 'logical'",
            )
            .bind(&target)
            .fetch_one(&mut db.connection)
            .await?;
            if caught_up {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .context("capture earlier tracker writes within 90s, last event none")?
}

async fn check_assignment_update(
    env: &Env,
    routes: &Routes,
    implementer: &Routes,
    issue: &mut Value,
    assignee: &str,
    reference: &str,
) -> anyhow::Result<()> {
    wait_for_capture(env).await?;

    let url = format!("{}/updates?query={reference}", routes.endpoint);
    let mut response = timeout(Duration::from_secs(10), async {
        let response = routes
            .client
            .request(Method::GET, url)
            .header(header::HOST, &routes.host)
            .bearer_auth(&routes.bearer)
            .send()
            .await?;
        let status = response.status();
        if status != StatusCode::OK {
            let body = response_body(response).await?;
            anyhow::bail!(
                "GET updates answered {status}: {}",
                String::from_utf8_lossy(&body)
            );
        }
        anyhow::Ok(response)
    })
    .await
    .context("open issue.list updates within 10s, last event none")??;

    let mut buffer = Vec::new();
    let mut expect = async |expected: &str| {
        loop {
            let Some(end) = buffer.windows(2).position(|pair| pair == b"\n\n") else {
                let chunk = response.chunk().await?.context("updates stream ended")?;
                buffer.extend_from_slice(&chunk);
                continue;
            };
            let event = std::str::from_utf8(&buffer[..end])?;
            if event.starts_with(':') {
                buffer.drain(..end + 2);
                continue;
            }
            let (name, data) = event
                .strip_prefix("event: ")
                .and_then(|event| event.split_once("\ndata: "))
                .context("invalid updates event")?;
            let queries: Vec<&str> = serde_json::from_str(data)?;
            ensure!(
                name == expected && queries.contains(&reference),
                "expected {expected} for issue.list, got {event}"
            );
            buffer.drain(..end + 2);
            return anyhow::Ok(());
        }
    };
    timeout(Duration::from_secs(10), expect("ready"))
        .await
        .context("issue.list ready within 10s, last event none")??;
    timeout(
        Duration::from_secs(20),
        revise(implementer, "edit", issue, json!({"assignee_id": assignee})),
    )
    .await
    .context("assign issue within 20s, last event ready")??;
    timeout(Duration::from_secs(10), expect("changed"))
        .await
        .context("issue.list changed within 10s, last event ready")??;
    drop(response);
    let rows = issue_list(routes, json!({"search": issue["number"]}))
        .await
        .context("read issue.list after changed")?;
    let updated = rows
        .iter()
        .find(|row| row["id"] == issue["id"])
        .context("assigned issue missing from issue.list after changed")?;
    assert_eq!(updated["assignee_id"], assignee);
    Ok(())
}

async fn grant_implementer(env: &Env, source: &Path, principal: &str) -> anyhow::Result<()> {
    let role = "implementer";
    let app_url = env.app_api_url(APP)?;
    control(
        &env.org,
        "member.grant",
        json!({
            "principal_id": principal, "project": env.triple.project, "env": env.triple.env,
        }),
    )
    .await?;
    wamn(
        &env.org,
        &["create-role", "--app-url", &app_url, "--role", role],
    )
    .await?;
    let grant = async |operation: &str| {
        wamn(
            &env.org,
            &[
                "grant-permission",
                "--app-url",
                &app_url,
                "--role",
                role,
                "--operation",
                operation,
            ],
        )
        .await
    };
    let tokens = fixture_operation_tokens(source)?;
    for operation in [
        "issue.edit",
        "issue.status_change",
        "issue_comment.create",
        "issue.files",
    ] {
        let token = tokens(operation)?;
        grant(sealed_operation_reference(token.as_str())).await?;
    }
    for operation in [HostOperation::FileGet, HostOperation::FileLookup] {
        grant(&file_route(operation)?.reference).await?;
    }
    wamn(
        &env.org,
        &[
            "grant-role",
            "--app-url",
            &app_url,
            "--role",
            role,
            "--user-id",
            principal,
        ],
    )
    .await?;
    Ok(())
}

async fn lookup_ids(routes: &Routes, model: &str) -> anyhow::Result<BTreeMap<String, Value>> {
    let mut page = read_value(routes, &route_path("", model, "query"), &json!({})).await?;
    page["item"]
        .as_array_mut()
        .with_context(|| format!("{model} rows"))?
        .iter_mut()
        .map(|row| {
            let Value::String(code) = row["code"].take() else {
                anyhow::bail!("{model} row has no code");
            };
            Ok((code, row["id"].take()))
        })
        .collect()
}

async fn open_example_issue(
    routes: &Routes,
    app: &Value,
    types: &BTreeMap<String, Value>,
    issues: &BTreeMap<&str, Value>,
    record: &Value,
) -> anyhow::Result<Value> {
    let type_code = record["type"].as_str().context("example issue type")?;
    let type_id = types
        .get(type_code)
        .with_context(|| format!("unknown issue type {type_code}"))?;
    let parent = record["parent"]
        .as_str()
        .map(|key| {
            issues
                .get(key)
                .map(|parent| &parent["id"])
                .with_context(|| format!("opened parent {key}"))
        })
        .transpose()?;
    let mut input = json!({
        "title": record["title"], "type_id": type_id, "parent_id": parent, "app": app,
        "description": record["description"], "acceptance_criteria": record["acceptance_criteria"],
    });
    if record["key"] == "adjustment" {
        input["description"] = json!("");
    }
    if record["key"] == "implementation" {
        input["acceptance_criteria"] = json!("");
    }
    command(routes, "open", input).await
}

async fn open(routes: &Routes, type_id: &Value, title: &str) -> anyhow::Result<Value> {
    command(routes, "open", json!({"title": title, "type_id": type_id})).await
}

async fn add_blocker(routes: &Routes, blocker: &Value, dependent: &Value) -> anyhow::Result<()> {
    command(
        routes,
        "add-dependency",
        json!({
            "blocker_id": blocker["id"], "blocked_id": dependent["id"],
        }),
    )
    .await?;
    Ok(())
}

async fn status(routes: &Routes, issue: &mut Value, status_id: &Value) -> anyhow::Result<()> {
    revise(
        routes,
        "status-change",
        issue,
        json!({"status_id": status_id}),
    )
    .await
}

async fn revise(
    routes: &Routes,
    action: &str,
    issue: &mut Value,
    mut fields: Value,
) -> anyhow::Result<()> {
    fields["id"] = issue["id"].clone();
    fields["expected_row_version"] = issue["row_version"].clone();
    let mut result = command(routes, action, fields).await?;
    issue["row_version"] = result["row_version"].take();
    Ok(())
}

async fn command(routes: &Routes, action: &str, fields: Value) -> anyhow::Result<Value> {
    let key = Uuid::new_v4().to_string();
    let reply = command_with_key(routes, action, &key, &key, fields).await?;
    value(reply).with_context(|| format!("call issue.{action}"))
}

async fn command_with_key(
    routes: &Routes,
    action: &str,
    request_id: &str,
    key: &str,
    mut fields: Value,
) -> anyhow::Result<Value> {
    fields["idempotency_key"] = json!(key);
    let path = route_path("", "issue", action);
    routes
        .post(&path, json!({"request_id": request_id, "value": fields}))
        .await
}

async fn create(routes: &Routes, model: &str, mut input: Value) -> anyhow::Result<Value> {
    let key = uuid::Uuid::now_v7().to_string();
    input
        .as_object_mut()
        .context("create request")?
        .entry("id")
        .or_insert_with(|| json!(key));
    input["request_id"] = json!(key);
    input["idempotency_key"] = json!(key);
    let path = route_path("", model, "create");
    value(routes.post(&path, input).await?).with_context(|| format!("call {path}"))
}

async fn listed(routes: &Routes, issue: &Value, filter: &str) -> anyhow::Result<bool> {
    let mut input = json!({"search": issue["number"]});
    input[filter] = json!(true);
    let issues = issue_list(routes, input).await?;
    Ok(issues.iter().any(|row| row["id"] == issue["id"]))
}

async fn issue_list(routes: &Routes, mut input: Value) -> anyhow::Result<Vec<Value>> {
    let fields = input.as_object_mut().context("issue.list request")?;
    for filter in ["status_ids", "type_ids", "priority_ids"] {
        fields.entry(filter).or_insert_with(|| json!([]));
    }
    let mut answer = read_value(routes, "/issue/list", &input).await?;
    match answer["rows"].take() {
        Value::Array(rows) => Ok(rows),
        _ => anyhow::bail!("issue.list returned no rows"),
    }
}

async fn read_value(routes: &Routes, path: &str, input: &Value) -> anyhow::Result<Value> {
    let (status, reply) = read(routes, path, input).await?;
    ensure!(status == 200, "{path} answered {status}: {reply}");
    let [reply] = serde_json::from_value::<[Value; 1]>(reply)
        .with_context(|| format!("{path} must return one response element"))?;
    value(reply).with_context(|| format!("call {path}"))
}

fn value(mut reply: Value) -> anyhow::Result<Value> {
    reply
        .get_mut("value")
        .map(Value::take)
        .with_context(|| format!("operation refused: {reply}"))
}

fn rows<'a>(answer: &'a Value, field: &str) -> anyhow::Result<&'a [Value]> {
    answer[field]
        .as_array()
        .map(Vec::as_slice)
        .with_context(|| format!("missing {field}"))
}

fn row_ids(rows: &[Value]) -> anyhow::Result<Vec<&Value>> {
    rows.iter()
        .map(|row| row.get("id").context("missing row ID"))
        .collect()
}
