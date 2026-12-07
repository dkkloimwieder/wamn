//! The Inventory MVP tracker example through deployed application routes.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::pin::pin;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::host::{control, member, reapply};
use common::request::{self, read, wamn};
use common::{Env, Org, Routes, fixture_operation_tokens};
use serde_json::{Value, json};
use sqlx::{Connection as _, PgConnection};
use uuid::Uuid;
use wamn_app::MAX_HOST_CALL_DURATION;
use wamn_package::sealed_operation_reference;
use wamn_routes::route_path;

const PACKAGE: &str = "wamn_issue_tracker";
const APP: &str = "wamn-issue-tracker";
const STORE: &str = "tracker-files";
const EXAMPLE: &str = include_str!("../../../apps/wamn_issue_tracker/example-data.json");
const GRAPH_LOCK: &str =
    include_str!("../../../apps/wamn_issue_tracker/command/issue/open/lock_graph.sql");

common::journey! {
    async fn tracker_inventory_mvp_reaches_done() -> anyhow::Result<()> {
        let source = request::fixture(PACKAGE);
        let env = deploy_tracker(&source).await?;
        let routes = Routes::for_app(&env, APP, env.org.token().await?)?;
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
        revise(&implementer_routes, "edit", implementation, json!({"assignee_id": assignee})).await?;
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

        // 4. Screenshot transfer on kind is tracked by wamn-rj158.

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
        let source = request::fixture(PACKAGE);
        let env = deploy_tracker(&source).await?;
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

async fn deploy_tracker(source: &Path) -> anyhow::Result<Env> {
    let env = Org::create().await?.apply(APP).await?;
    bind_files(&env).await?;
    env.deploy(source, APP).await?;
    Ok(env)
}

async fn bind_files(env: &Env) -> anyhow::Result<()> {
    control(
        &env.org,
        "connection.write",
        json!({
            "project": env.triple.project,
            "env": env.triple.env,
            "name": STORE,
            "integration_type": "gcs",
            "auth_type": "custom",
            "credential": "{}",
            "parameters": {
                "provider": "gcs",
                "container": format!("{}-tracker", env.org.name),
                "prefix": "files"
            },
        }),
    )
    .await?;
    reapply(env, |file| {
        file["connections"] = json!({(STORE): {"version": 1}});
        file["projects"][0]["apps"][APP]["connections"] = json!({"files": STORE});
    })
    .await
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
    let tokens = fixture_operation_tokens(source)?;
    for operation in ["issue.edit", "issue.status_change", "issue_comment.create"] {
        let token = tokens(operation)?;
        wamn(
            &env.org,
            &[
                "grant-permission",
                "--app-url",
                &app_url,
                "--role",
                role,
                "--operation",
                sealed_operation_reference(token.as_str()),
            ],
        )
        .await?;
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
