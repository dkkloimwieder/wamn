//! Application rollback and project deactivation through product commands.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::host::{
    FIXTURE, FIXTURE_PACKAGE, control, fixture, ready, runtime, workflow_list_status,
};
use common::nats::capture_messages;
use common::request::{delete_host, until, wait_host_restarted, wamn};
use common::{
    App, Env, Org, Routes, active_project_cluster, observe_project_cluster, probe_image,
    probe_template, run, run_job,
};
use futures_util::StreamExt as _;
use futures_util::future::try_join_all;
use hyper::StatusCode;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Namespace, Pod, Secret};
use kube::api::{
    ApiResource, DeleteParams, DynamicObject, GroupVersionKind, ListParams, Patch, PatchParams,
};
use kube::core::Selector;
use kube::{Api, ResourceExt as _};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout};
use wamn_env::app_chart::plan::workload_name;
use wamn_event::{Op, SourceEvent};
use wamn_http_client::HttpClient;
use wamn_kubernetes::job::OPERATION_ANNOTATION;
use wamn_kubernetes::web_release::PACKAGE_DIGEST_ANNOTATION;
use wamn_registry::{name, resource_names};

/// The CLI allows 16 minutes for a Job after submission, including the host drain.
const COMMAND_DEADLINE: Duration = Duration::from_mins(17);
const FAILED_ROLLOUT_DEADLINE: Duration = Duration::from_mins(20);
const OBSERVE_DEADLINE: Duration = Duration::from_mins(5);
const CALL_DEADLINE: Duration = Duration::from_secs(10);

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_CAPTURE_DISABLED_SOURCE",
    async fn deploying_the_first_and_removing_the_last_table_preserves_capture() -> anyhow::Result<()> {
        let empty = rollback_source("WAMN_CAPTURE_DISABLED_SOURCE")?;
        let single = wamn_build_output::package_workspace(&empty).with_file_name(".capture-single").join("fixtures").join(FIXTURE_PACKAGE);
        let env = Org::create().await?.apply(FIXTURE).await?;
        let original = common::capture::mark(&env).await?;
        let published_tables = async || -> anyhow::Result<Vec<(String, String)>> {
            let mut project = env.observe().await?;
            Ok(sqlx::query_as(
                "SELECT schemaname::text, tablename::text FROM pg_publication_tables WHERE pubname=$1",
            ).bind(&original.name).fetch_all(&mut project.connection).await?)
        };
        ensure!(published_tables().await?.is_empty(), "new project published tables");
        env.deploy(&single, FIXTURE).await?;
        ensure!(
            matches!(published_tables().await?.as_slice(), [(schema, table)] if schema == "inventory" && table == "entry"),
            "first deploy must publish only inventory.entry"
        );
        ensure!(common::capture::observe(&env).await? == original, "first deploy changed capture");
        env.deploy(&empty, FIXTURE).await?;
        ensure!(published_tables().await?.is_empty(), "last table remained published");
        ensure!(common::capture::observe(&env).await? == original, "empty deploy changed capture");
        Ok(())
    }
}

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_CAPTURE_FILTERED_SOURCE, env:WAMN_CAPTURE_DISABLED_SOURCE",
    async fn package_capture_and_recovery_follow_published_changes() -> anyhow::Result<()> {
        let filtered = rollback_source("WAMN_CAPTURE_FILTERED_SOURCE")?;
        let disabled = rollback_source("WAMN_CAPTURE_DISABLED_SOURCE")?;
        let app = App::prepare(&filtered, FIXTURE).await?;
        let env = &app.env;
        let triple = &env.triple;
        let mut system = env.org.cluster.observe_system().await?;
        let instance = wamn_env::registry::deployment::instance_suffix(&mut system.connection, triple)
            .await?.context("active project instance")?;
        let capture = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);

        // Simulate the membership lost when PostgreSQL drops and recreates a table.
        let quoted = postgres_protocol::escape::escape_identifier(&capture);
        common::inject_project_fault(env, &format!("ALTER PUBLICATION {quoted} DROP TABLE inventory.widget")).await?;
        apply_capture_fixture(env, &filtered).await?;

        let (_forward, mut messages) = capture_messages(env).await?;
        let first = create_widget(&app.routes).await?;
        let id = uuid::Uuid::now_v7().to_string();
        let excluded = app.routes.post("/small_counter/create", serde_json::json!({
            "request_id": id, "idempotency_key": id, "label": "capture fixture"
        })).await?;
        assert_eq!(excluded["value"]["label"], "capture fixture");
        let last = uuid::Uuid::now_v7().to_string();
        let created = app.routes.create(&last, &last, &last, "priority").await?;
        assert_eq!(created["value"]["id"], last);
        let commit = timeout(OBSERVE_DEADLINE, async {
            let mut seen = std::collections::HashSet::new();
            let mut latest = 0;
            while seen.len() < 2 {
                let message = messages.next().await.context("source stream ended")??;
                let SourceEvent::Cdc(event) = SourceEvent::decode(&message.payload)?;
                assert_eq!(event.entity, "widget");
                let id = event.key["id"].as_str().context("widget key")?;
                let image = event.new.context("widget insert image")?;
                ensure!(image["id"] == id, "widget insert key mismatch");
                assert!(id == first || id == last);
                seen.insert(id.to_owned());
                latest = latest.max(event.identity.commit_lsn);
            }
            Ok::<_, anyhow::Error>(latest)
        }).await??;
        let lsn = format!("{:X}/{:X}", commit >> 32, commit & 0xFFFF_FFFF);

        let deployments = Api::<Deployment>::namespaced(env.org.cluster.client.clone(), &env.namespace());
        let reader = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
        deployments.patch_scale(&reader, &PatchParams::default(), &Patch::Merge(serde_json::json!({"spec": {"replicas": 0}}))).await?;
        let mut project = env.observe().await?;
        until(OBSERVE_DEADLINE, "the capture login disconnects", async || {
            let inactive: bool = sqlx::query_scalar("SELECT NOT active FROM pg_replication_slots WHERE slot_name = $1")
                .bind(&capture).fetch_one(&mut project.connection).await?;
            Ok(inactive.then_some(()))
        }).await?;
        let slot = postgres_protocol::escape::escape_literal(&capture);
        common::inject_project_fault(env, &format!("SELECT pg_replication_slot_advance({slot}, pg_current_wal_lsn())")).await?;
        let clusters = project_api(env, "postgresql.cnpg.io", "Cluster", "clusters");
        let active = active_project_cluster(&env.org.cluster, triple).await?;
        let cluster = clusters.get(&active).await?;
        let original = &cluster.data["spec"]["postgresql"]["parameters"]["idle_replication_slot_timeout"];
        let effective: String = sqlx::query_scalar("SHOW idle_replication_slot_timeout")
            .fetch_one(&mut project.connection).await?;
        let set_timeout = async |value: &Value| {
            // A null merge patch removes the parameter if it was absent.
            let patch = serde_json::json!({"spec": {"postgresql": {"parameters": {
                "idle_replication_slot_timeout": value
            }}}});
            clusters.patch(&active, &PatchParams::default(), &Patch::Merge(patch)).await
        };
        set_timeout(&serde_json::json!("1s")).await?;
        let position = until(OBSERVE_DEADLINE, "the newer slot position is invalidated", async || {
            common::inject_project_fault(env, "CHECKPOINT").await?;
            Ok(sqlx::query_scalar::<_,String>("SELECT confirmed_flush_lsn::text
                FROM pg_replication_slots WHERE slot_name = $1 AND invalidation_reason IS NOT NULL
                AND confirmed_flush_lsn > $2::text::pg_lsn")
                .bind(&capture).bind(&lsn).fetch_optional(&mut project.connection).await?)
        }).await;
        set_timeout(original).await?;
        until(OBSERVE_DEADLINE, "PostgreSQL restores the idle replication slot timeout", async || {
            let current: String = sqlx::query_scalar("SHOW idle_replication_slot_timeout")
                .fetch_one(&mut project.connection).await?;
            Ok((current == effective).then_some(()))
        }).await?;
        let position = position?;

        let mut recover = env.org.command().await?;
        recover.args(["recover-capture-gap", "--project", triple.project.as_str(), "--env"]).arg(&env.file);
        run(recover).await?;
        let gap: (bool, bool, bool) = sqlx::query_as("SELECT start_lsn = $2::text::pg_lsn,
                 start_at = r.created_at, end_lsn >= start_lsn
             FROM registry.capture_gap JOIN registry.event_reader r USING (org, project, env) WHERE capture_gap.slot = $1 AND resync_at IS NULL")
            .bind(&capture).bind(&position)
            .fetch_one(&mut system.connection).await?;
        assert_eq!(gap, (true, true, true));

        let mut close = env.org.command().await?;
        close.args(["close-capture-gap", "--project", triple.project.as_str(), "--env"]).arg(&env.file);
        run(close).await?;
        let refusal = apply_capture_fixture(env, &disabled).await.unwrap_err();
        ensure!(
            refusal.to_string().contains(&format!(
                "Package {FIXTURE_PACKAGE} cannot change capture for model changes_item after creation"
            )),
            "expected the capture change refusal for {FIXTURE_PACKAGE}.changes_item"
        );
        assert!(deployments.get_opt(&reader).await?.is_some());
        let mut project = env.observe().await?;
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_replication_slots WHERE slot_name = $1)")
            .bind(&capture).fetch_one(&mut project.connection).await?;
        assert!(exists);
        Ok(())
    }
}

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_INSTALLED_DIGEST_A_SOURCE, env:WAMN_INSTALLED_DIGEST_B_SOURCE",
    async fn failed_deploy_reports_key_loss_and_keeps_capture() -> anyhow::Result<()> {
        let original = rollback_source("WAMN_INSTALLED_DIGEST_A_SOURCE")?;
        let changed = rollback_source("WAMN_INSTALLED_DIGEST_B_SOURCE")?;
        let app = App::prepare(&original, FIXTURE).await?;
        let env = &app.env;
        let triple = &env.triple;
        let mut system = env.org.cluster.observe_system().await?;
        let instance = wamn_env::registry::deployment::instance_suffix(&mut system.connection, triple)
            .await?.context("active project instance")?;
        drop(system);
        let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
        let require_tables = async |counter_has_key: bool| -> anyhow::Result<()> {
            let mut project = env.observe().await?;
            for (table, expected) in [("small_counter", counter_has_key), ("widget", true)] {
                let has_key: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM pg_index WHERE indrelid = r.prrelid AND indisprimary)
                     FROM pg_publication_rel r JOIN pg_publication p ON p.oid = r.prpubid
                     WHERE p.pubname = $1 AND r.prrelid = $2::text::regclass",
                ).bind(&publication).bind(format!("inventory.{table}"))
                    .fetch_one(&mut project.connection).await
                    .with_context(|| format!("read publication membership for inventory.{table}"))?;
                assert_eq!(has_key, expected, "primary key on inventory.{table}");
            }
            Ok(())
        };
        require_tables(true).await?;
        let id = uuid::Uuid::now_v7().to_string();
        let counter = app.routes.post("/small_counter/create", serde_json::json!({
            "request_id": id, "idempotency_key": id, "label": "existing counter"
        })).await?;
        assert_eq!(counter["value"]["label"], "existing counter");

        let refusal = env.deploy(&changed, FIXTURE).await.unwrap_err();
        ensure!(
            refusal.to_string().contains("inventory.small_counter"),
            "deploy did not name the table without a key"
        );
        require_tables(false).await?;
        within(OBSERVE_DEADLINE, "widget event after the failed deploy", async {
            let (_forward, messages) = capture_messages(env).await?;
            let widget = create_widget(&app.routes).await?;
            require_widget_event(messages, &widget, Op::Insert).await
        }).await
    }
}

async fn apply_capture_fixture(env: &Env, source: &std::path::Path) -> anyhow::Result<()> {
    let output = wamn_build_output::output_root(source);
    wamn_build_output::fingerprint::read(&output).context("read the prepared capture fixture")?;
    let mut publish = env.org.command().await?;
    publish.arg("publish").arg(output);
    let digest = run(publish).await?;
    let mut apply = env.org.command().await?;
    apply
        .args([
            "schema",
            "apply",
            FIXTURE,
            "--release",
            digest.trim(),
            "--env",
        ])
        .arg(&env.file);
    run(apply).await.map(drop)
}

common::journey! {
    async fn failed_rollout_keeps_the_serving_instances() -> anyhow::Result<()> {
        let original = rollback_source("WAMN_ROLLBACK_FIXTURE_SOURCE")?;
        let broken = rollback_source("WAMN_ROLLBACK_FIXTURE_FAILED_SOURCE")?;
        let next = rollback_source("WAMN_ROLLBACK_FIXTURE_NEXT_SOURCE")?;
        let app = App::prepare(&original, FIXTURE).await.context("deploy the original fixture")?;
        let env = &app.env;
        let routes = &app.routes;
        let widget = create_widget(routes).await?;
        require_version(routes, &widget, Version::One).await?;
        let triple = &env.triple;
        let release = resource_names::app_release_name(
            &triple.org,
            &triple.project,
            &triple.env,
            &FIXTURE.parse()?,
        );
        let workload = workload_name(&release);
        let client = &env.org.cluster.client;
        let namespace = &wamn_registry::name::env_key(&triple.org, &triple.env);
        let daemon_sets = runtime(client, namespace, "WorkloadDaemonSet", "workloaddaemonsets");
        let instances = runtime(client, namespace, "Workload", "workloads");
        let original = daemon_sets.get(&workload).await?;
        let original_digest = original
            .metadata
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.get("wamn.package-digest"))
            .context("original workload package digest")?;
        let owner = original.metadata.uid.as_deref().context("original workload UID")?;
        let serving = owned_instances(&instances, owner).await?;
        ensure!(!serving.is_empty(), "the original release runs no instance");

        let deploy = async {
            let Err(error) = env.deploy(&broken, FIXTURE).await else {
                anyhow::bail!("the failing release reported success");
            };
            ensure!(
                !error.is::<tokio::time::error::Elapsed>(),
                "deploy did not report an outcome: {error:#}"
            );
            eprintln!("expected rollout failure: {error:#}");
            Ok(())
        };
        let observe = until(
            FAILED_ROLLOUT_DEADLINE,
            "an instance of the failing release is created",
            || async {
                let current = owned_instances(&instances, owner).await?;
                Ok(current
                    .iter()
                    .any(|(uid, template)| {
                        serving.get(uid).is_none_or(|serving| serving != template)
                    })
                    .then_some(()))
            },
        );
        tokio::try_join!(deploy, observe)?;

        let restored = daemon_sets.get(&workload).await?;
        ensure!(
            restored
                .metadata
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.get("wamn.package-digest"))
                == Some(original_digest),
            "the deploy did not restore the original package"
        );
        let kept = owned_instances(&instances, owner).await?;
        ensure!(
            serving.iter().all(|(uid, template)| kept.get(uid) == Some(template)),
            "the deploy did not keep the original serving instances"
        );
        require_version(routes, &widget, Version::One).await?;

        env.deploy(&next, FIXTURE).await.context("deploy the next healthy release")?;
        require_version(routes, &widget, Version::Two).await
    }
}

/// The instances that a WorkloadDaemonSet controls, by UID, with the template hash of each.
async fn owned_instances(
    instances: &Api<DynamicObject>,
    owner: &str,
) -> anyhow::Result<BTreeMap<String, String>> {
    Ok(instances
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|instance| {
            instance.metadata.deletion_timestamp.is_none()
                && instance
                    .metadata
                    .owner_references
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|reference| reference.controller == Some(true) && reference.uid == owner)
        })
        .filter_map(|instance| {
            let template = instance
                .metadata
                .annotations
                .as_ref()?
                .get("runtime.wasmcloud.dev/workload-daemonset-generation")?
                .clone();
            Some((instance.metadata.uid?, template))
        })
        .collect())
}

common::journey! {
    async fn rollback_serves_every_call_through_web() -> anyhow::Result<()> {
        let original_source = rollback_source("WAMN_ROLLBACK_FIXTURE_SOURCE")?;
        let next_source = rollback_source("WAMN_ROLLBACK_FIXTURE_NEXT_SOURCE")?;
        let mut app = App::prepare(&original_source, FIXTURE).await.context("prepare rollback fixture version 1")?;
        app.routes.client = HttpClient::builder(CALL_DEADLINE).build()?;
        let env = &app.env;
        let routes = &app.routes;
        let widget = create_widget(routes).await?;
        require_version(routes, &widget, Version::One).await?;

        let triple = &env.triple;
        let release = resource_names::app_release_name(
            &triple.org,
            &triple.project,
            &triple.env,
            &FIXTURE.parse()?,
        );
        let workload = workload_name(&release);
        let workloads = runtime(
            &env.org.cluster.client,
            &env.namespace(),
            "WorkloadDaemonSet",
            "workloaddaemonsets",
        );
        let (revision, original) = within(OBSERVE_DEADLINE, "read version 1 workload", async {
            let object = workloads.get(&workload).await?;
            let revision: NonZeroU32 = object
                .metadata
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.get("wamn.release-revision"))
                .context("the version 1 workload has no Helm revision")?
                .parse()
                .context("parse the version 1 Helm revision")?;
            Ok((revision, component_digests(&object)?))
        })
        .await?;

        env.deploy(&next_source, FIXTURE).await.context("deploy rollback fixture version 2")?;
        let second = within(OBSERVE_DEADLINE, "read version 2 workload", async {
            component_digests(&workloads.get(&workload).await?)
        })
        .await?;
        ensure!(
            original
                .iter()
                .any(|(name, digest)| { second.get(name).is_some_and(|deployed| deployed != digest) }),
            "the fixture versions need different component digests: {original:?} and {second:?}"
        );
        require_version(routes, &widget, Version::Two).await?;

        let mut command = env.org.command().await?;
        command
            .args([
                "rollback",
                FIXTURE,
                "--revision",
                &revision.to_string(),
                "--env",
            ])
            .arg(&env.file);
        let (complete, completion) = oneshot::channel();
        let rollout = async {
            let result = async {
                within(COMMAND_DEADLINE, "roll back the fixture", run(command)).await?;
                let waiting = "version 1 WorkloadDaemonSet becomes Ready";
                within(
                    OBSERVE_DEADLINE,
                    waiting,
                    until(OBSERVE_DEADLINE, waiting, || async {
                        let Some(object) = workloads.get_opt(&workload).await? else {
                            return Ok(None);
                        };
                        Ok(
                            (workload_ready(&object) && component_digests(&object)? == original)
                                .then_some(()),
                        )
                    }),
                )
                .await
            }
            .await;
            let _ = complete.send(result.is_ok());
            result
        };
        // Poll the client first so its first request starts before the rollback command.
        let ((calls, restored), rollout) =
            tokio::join!(biased; call_during_rollback(routes, &widget, completion), rollout);
        let failures: Vec<_> = calls
            .iter()
            .filter_map(|call| {
                let error = call.result.as_ref().err()?;
                let status = call
                    .status
                    .map_or_else(|| "unavailable".into(), |code| code.to_string());
                Some(format!(
                    "+{:?}, status {status}, error {error:#}",
                    call.time
                ))
            })
            .collect();
        ensure!(
            failures.is_empty(),
            "{} of {} calls failed during rollback:\n{}\nRollback and readiness: {rollout:?}",
            failures.len(),
            calls.len(),
            failures.join("\n"),
        );
        rollout?;
        ensure!(
            restored,
            "the web edge did not serve version 1 within {OBSERVE_DEADLINE:?} after rollback and readiness"
        );
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Version {
    One,
    Two,
}

#[derive(Debug)]
struct Call {
    time: Duration,
    status: Option<StatusCode>,
    result: anyhow::Result<Version>,
}

async fn call_during_rollback(
    routes: &Routes,
    widget: &str,
    mut completion: oneshot::Receiver<bool>,
) -> (Vec<Call>, bool) {
    let start = Instant::now();
    let mut calls = Vec::new();
    let mut recovery_deadline = None;
    loop {
        let call = widget_version(routes, widget, start).await;
        let version_one = matches!(call.result, Ok(Version::One));
        calls.push(call);
        if recovery_deadline.is_none() {
            match completion.try_recv() {
                Ok(true) => recovery_deadline = Some(Instant::now() + OBSERVE_DEADLINE),
                Ok(false) | Err(oneshot::error::TryRecvError::Closed) => return (calls, false),
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
        }
        if let Some(end) = recovery_deadline
            && (version_one || Instant::now() >= end)
        {
            return (calls, version_one);
        }
    }
}

async fn widget_version(routes: &Routes, widget: &str, start: Instant) -> Call {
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
        let bytes = common::response_body(response)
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

async fn require_version(routes: &Routes, widget: &str, version: Version) -> anyhow::Result<()> {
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

fn rollback_source(export: &str) -> anyhow::Result<PathBuf> {
    let path = std::env::var_os(export)
        .map(PathBuf::from)
        .with_context(|| {
            format!("{export} is missing; use the exports from cargo xtask prepare-tests")
        })?;
    ensure!(
        path.ends_with(FIXTURE_PACKAGE) && path.join("wamn.k").is_file(),
        "{export} does not name a {FIXTURE_PACKAGE} source package: {}",
        path.display()
    );
    Ok(path)
}

fn component_digests(workload: &DynamicObject) -> anyhow::Result<BTreeMap<String, String>> {
    #[derive(Deserialize)]
    struct Config {
        components: Vec<Component>,
    }

    #[derive(Deserialize)]
    struct Component {
        name: String,
        digest: String,
    }

    // The chart passes the application component digests to the host in this configuration.
    let config = workload.data["spec"]["template"]["spec"]["components"]
        .as_array()
        .and_then(|components| {
            components
                .iter()
                .find_map(|component| component["localResources"]["config"]["wamn.app"].as_str())
        })
        .context("the WorkloadDaemonSet has no wamn.app configuration")?;
    let config: Config = serde_json::from_str(config).context("decode wamn.app configuration")?;
    ensure!(
        !config.components.is_empty(),
        "the WorkloadDaemonSet has no application components"
    );
    Ok(config
        .components
        .into_iter()
        .map(|component| (component.name, component.digest))
        .collect())
}

fn workload_ready(workload: &DynamicObject) -> bool {
    workload.metadata.deletion_timestamp.is_none()
        && workload.data["status"]["conditions"]
            .as_array()
            .is_some_and(|conditions| {
                conditions
                    .iter()
                    .any(|condition| condition["type"] == "Ready" && condition["status"] == "True")
            })
}

common::journey! {
    async fn env_and_org_deactivation_stop_compute_and_preserve_capture() -> anyhow::Result<()> {
        let app = App::prepare(&fixture(), FIXTURE).await?;
        let env = &app.env;
        let org = &env.org;
        let triple = &env.triple;
        let widget = create_widget_with_code(&app.routes, "standard").await?;
        let original = Compute::observe(env).await?;
        let target = || serde_json::json!({"project": triple.project, "env": triple.env});

        control(org, "env.deactivate", target()).await?;
        original.require_stopped(env).await?;
        let before = worker_jobs(env).await?;
        let mut deploy = target();
        deploy["app"] = FIXTURE.into();
        deploy["release"] = original.release.as_str().into();
        let reply = common::host::control_reply(org, "app.deploy", deploy).await?;
        ensure!(
            reply["error"]["detail"]["message"] == wamn_env::env::worker::INACTIVE_ENV,
            "deploy did not report the inactive environment"
        );
        ensure!(worker_jobs(env).await? == before, "refused deploy changed the worker Jobs");

        control(org, "env.activate", target()).await?;
        original.require_restored(&app, &widget).await?;
        within(OBSERVE_DEADLINE, "capture after environment activation", async {
            let (_forward, messages) = capture_messages(env).await?;
            let second = create_widget_with_code(&app.routes, "priority").await?;
            require_widget_event(messages, &second, Op::Insert).await
        }).await?;

        let mut deactivate = org.cluster.command();
        deactivate.args(["org", "deactivate", org.name.as_str()]);
        run(deactivate).await?;
        original.require_stopped(env).await?;
        let mut activate = org.cluster.command();
        activate.args(["org", "activate", org.name.as_str()]);
        run(activate).await?;
        original.require_restored(&app, &widget).await?;
        within(
            OBSERVE_DEADLINE,
            "capture after org activation",
            require_update_event(env, &app.routes, &widget, "reactivate", "reactivated"),
        ).await
    }
}

common::journey! {
    async fn org_deactivation_reports_one_failed_environment_and_succeeds_on_retry() -> anyhow::Result<()> {
        use k8s_openapi::api::core::v1::ResourceQuota;

        let source = fixture();
        let dev = Org::create().await?.apply(FIXTURE).await?;
        dev.deploy(&source, FIXTURE).await?;
        let org = &dev.org;
        let preview = common::request::OtherEnv::apply(org, "preview", FIXTURE).await?;
        let mut deploy = org.command().await?;
        deploy.arg("deploy").arg(&source).args(["--app", FIXTURE, "--env"]).arg(&preview.file);
        run(deploy).await?;
        let first = ComputePods::new(org, &dev.triple).await?;
        let second = ComputePods::new(org, &preview.triple).await?;
        first.require_ready().await?;
        second.require_ready().await?;

        let activity = |action: &str| {
            let mut command = org.cluster.command();
            command.args(["org", action, org.name.as_str()]);
            run(command)
        };
        // The org visits dev before preview. Only dev must refuse the worker Job.
        let quotas = Api::<ResourceQuota>::namespaced(org.cluster.client.clone(), &dev.namespace());
        let quota = "refuse-worker-jobs";
        let limit = serde_json::from_value(serde_json::json!({
            "metadata": {"name": quota},
            "spec": {"hard": {"count/jobs.batch": "0"}}
        }))?;
        quotas.create(&kube::api::PostParams::default(), &limit).await?;
        let partial = async {
            let Err(error) = activity("deactivate").await else {
                anyhow::bail!("org deactivation succeeded with worker Jobs refused");
            };
            let failed = format!("{}/{}", org.name, dev.triple.env);
            ensure!(
                error.to_string().lines().any(|line| line.contains(&failed) && line.contains(quota)),
                "deactivation did not report quota {quota} for {failed}"
            );
            let mut observer = org.cluster.observe_system().await?;
            let active: bool = sqlx::query_scalar("SELECT active FROM registry.org WHERE id=$1")
                .bind(org.name.as_str())
                .fetch_one(&mut observer.connection)
                .await?;
            ensure!(!active, "org remained active after partial shutdown");
            second.require_stopped().await
        }.await;
        // Remove the quota and reopen the org even when an observation failed.
        quotas.delete(quota, &DeleteParams::default()).await?;
        activity("activate").await?;
        partial?;
        first.require_ready().await?;
        second.require_ready().await?;

        let retry = async {
            activity("deactivate").await?;
            first.require_stopped().await?;
            second.require_stopped().await
        }.await;
        activity("activate").await?;
        retry
    }
}

struct ComputePods {
    pods: Api<Pod>,
    hosts: ListParams,
    readers: ListParams,
}

impl ComputePods {
    async fn new(org: &Org, triple: &wamn_registry::Triple) -> anyhow::Result<Self> {
        let client = &org.cluster.client;
        let namespace = name::env_key(&org.name, &triple.env);
        let reader = name::cdc_reader_name(&org.name, &triple.project, &triple.env);
        let spec = Api::<Deployment>::namespaced(client.clone(), &namespace)
            .get(&reader)
            .await?
            .spec
            .context("reader Deployment spec")?;
        let hosts = name::host_selector(&name::env_host_name(&org.name, &triple.env));
        Ok(Self {
            pods: Api::namespaced(client.clone(), &namespace),
            hosts: ListParams::default().labels(&hosts),
            readers: ListParams::default().labels_from(&Selector::try_from(spec.selector)?),
        })
    }

    async fn ready(&self, hosts: &[Pod]) -> anyhow::Result<bool> {
        let readers = self.pods.list(&self.readers).await?;
        Ok(!hosts.is_empty()
            && hosts.iter().all(ready)
            && matches!(readers.items.as_slice(), [reader] if ready(reader)))
    }

    async fn require_ready(&self) -> anyhow::Result<()> {
        until(OBSERVE_DEADLINE, "host and reader ready", || async {
            let hosts = self.pods.list(&self.hosts).await?;
            Ok(self.ready(&hosts.items).await?.then_some(()))
        })
        .await
    }

    async fn stopped(&self) -> anyhow::Result<bool> {
        let hosts = self.pods.list_metadata(&self.hosts).await?;
        let readers = self.pods.list_metadata(&self.readers).await?;
        Ok(hosts.items.is_empty() && readers.items.is_empty())
    }

    async fn require_stopped(&self) -> anyhow::Result<()> {
        until(
            OBSERVE_DEADLINE,
            "no host or reader pod remains",
            || async { Ok(self.stopped().await?.then_some(())) },
        )
        .await
    }
}

async fn worker_jobs(env: &Env) -> anyhow::Result<BTreeSet<String>> {
    let jobs = Api::<Job>::namespaced(env.org.cluster.client.clone(), &env.namespace());
    jobs.list_metadata(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|job| job.annotations().contains_key(OPERATION_ANNOTATION))
        .map(|job| job.metadata.name.context("worker Job name"))
        .collect()
}

async fn retained_resources(env: &Env) -> anyhow::Result<BTreeMap<String, String>> {
    let client = &env.org.cluster.client;
    let namespace = env.namespace();
    let secrets = Api::<Secret>::namespaced(client.clone(), &namespace);
    let current = Api::<Namespace>::all(client.clone())
        .get_metadata(&namespace)
        .await?;
    ensure!(
        current.metadata.deletion_timestamp.is_none(),
        "namespace is terminating"
    );
    let mut retained =
        BTreeMap::from([(namespace, current.metadata.uid.context("namespace UID")?)]);
    let purposes = wamn_identity_protocol::nats::ENV_USERS
        .into_iter()
        .map(|(purpose, _)| purpose);
    for purpose in purposes.chain(["cdc"]) {
        let key = name::env_nats_secret(&env.triple.org, &env.triple.env, purpose);
        let current = secrets.get_metadata(&key).await?.metadata;
        ensure!(
            current.deletion_timestamp.is_none(),
            "NATS Secret {key} is terminating"
        );
        retained.insert(key, current.uid.context("NATS Secret UID")?);
    }
    Ok(retained)
}

struct Compute {
    capture: common::capture::Capture,
    hosts: usize,
    workloads: usize,
    pods: ComputePods,
    release: String,
    retained: BTreeMap<String, String>,
}

impl Compute {
    async fn observe(env: &Env) -> anyhow::Result<Self> {
        let capture = common::capture::mark(env).await?;
        let client = &env.org.cluster.client;
        let namespace = env.namespace();
        let triple = &env.triple;
        let owners =
            common::host::app_objects(env, "WorkloadDaemonSet", "workloaddaemonsets", FIXTURE)
                .await?;
        let [owner] = owners.as_slice() else {
            anyhow::bail!("expected the fixture WorkloadDaemonSet");
        };
        let instances = runtime(client, &namespace, "Workload", "workloads");
        let uid = owner
            .metadata
            .uid
            .as_deref()
            .context("fixture WorkloadDaemonSet UID")?;
        let workloads = owned_instances(&instances, uid).await?.len();
        let hosts = common::host::host_pods(env).await?.len();
        ensure!(
            hosts > 0 && workloads > 0,
            "fixture has no hosts or workloads"
        );
        let release = owner
            .annotations()
            .get(PACKAGE_DIGEST_ANNOTATION)
            .context("fixture release digest")?
            .to_owned();
        Ok(Self {
            capture,
            hosts,
            workloads,
            release,
            pods: ComputePods::new(&env.org, triple).await?,
            retained: retained_resources(env).await?,
        })
    }

    async fn require_stopped(&self, env: &Env) -> anyhow::Result<()> {
        let client = &env.org.cluster.client;
        let namespace = env.namespace();
        let workloads = runtime(client, &namespace, "Workload", "workloads");
        until(
            COMMAND_DEADLINE,
            "no host, workload or reader remains",
            || async {
                let instances = workloads.list(&ListParams::default()).await?.items;
                Ok((instances.is_empty() && self.pods.stopped().await?).then_some(()))
            },
        )
        .await?;
        ensure!(
            retained_resources(env).await? == self.retained,
            "shutdown replaced the namespace or NATS Secrets"
        );
        let mut project = env.observe().await?;
        ensure!(
            common::capture::paused(env, &mut project.connection, &self.capture.name).await?
                == self.capture,
            "shutdown replaced capture"
        );
        Ok(())
    }

    async fn require_restored(&self, app: &App, widget: &str) -> anyhow::Result<()> {
        let env = &app.env;
        until(
            COMMAND_DEADLINE,
            "original compute counts are ready",
            || async {
                let hosts = common::host::host_pods(env).await?;
                let instances =
                    common::host::app_objects(env, "Workload", "workloads", FIXTURE).await?;
                Ok((hosts.len() == self.hosts
                    && self.pods.ready(&hosts).await?
                    && instances.len() == self.workloads
                    && instances.iter().all(workload_ready))
                .then_some(()))
            },
        )
        .await?;
        ensure!(
            common::capture::observe(env).await? == self.capture,
            "activation replaced capture"
        );
        require_version(&app.routes, widget, Version::One).await
    }
}

common::journey! {
    async fn plain_delete_keeps_capture_and_apply_reuses_the_cluster() -> anyhow::Result<()> {
        let app = App::prepare(&fixture(), FIXTURE).await.context("prepare the fixture")?;
        let env = &app.env;
        let platform = &env.org.cluster;
        let namespace = &env.namespace();
        let widget = create_widget(&app.routes).await?;
        let clusters = project_api(env, "postgresql.cnpg.io", "Cluster", "clusters");
        let certificates = project_api(
            env,
            "cert-manager.io",
            "Certificate",
            "certificates",
        );
        let secrets = Api::<Secret>::namespaced(platform.client.clone(), namespace);
        let capture = async {
            let kept = active_project_cluster(platform, &env.triple).await?;
            wait_cluster_ready(&clusters, &kept).await?;
            let mut signed = Vec::new();
            for certificate in release_objects(env, &certificates).await? {
                let name = certificate
                    .metadata
                    .name
                    .context("a project Certificate has no name")?;
                let secret = certificate.data["spec"]["secretName"]
                    .as_str()
                    .with_context(|| format!("Certificate {name} has no secretName"))?;
                secrets
                    .get_metadata(secret)
                    .await
                    .with_context(|| format!("read Secret {secret} before delete"))?;
                signed.push((name, secret.to_owned()));
            }
            Ok((kept, signed))
        };
        let (kept, signed) = within(
            OBSERVE_DEADLINE,
            "capture the active Cluster and certificates",
            capture,
        )
        .await?;
        within(
            OBSERVE_DEADLINE,
            "probe product access before plain delete",
            probe_project_primary(env, &kept, "connected"),
        )
        .await?;

        let original = common::capture::mark(env).await?;
        plain_delete(env).await?;
        let routes = &app.routes;
        let create = format!("{}/widget/create", routes.endpoint);
        until(OBSERVE_DEADLINE, "web removes the deactivated app route", || async {
            let response = routes
                .client
                .post(&create)
                .header("Host", &routes.host)
                .bearer_auth(&routes.bearer)
                .json(&serde_json::json!([{
                    "request_id": widget, "id": widget, "idempotency_key": widget, "code": "standard"
                }]))
                .send()
                .await?;
            Ok((response.status() == StatusCode::NOT_FOUND).then_some(()))
        })
        .await?;
        let retained = async {
            require_no_active_project(env).await?;
            wait_cluster_ready(&clusters, &kept).await?;
            for (certificate, secret) in &signed {
                require_present(&certificates, certificate).await?;
                let metadata = secrets
                    .get_metadata(secret)
                    .await
                    .with_context(|| format!("read retained Secret {secret}"))?
                    .metadata;
                ensure!(
                    metadata.deletion_timestamp.is_none(),
                    "retained Secret {secret} is being deleted"
                );
            }
            let mut database = observe_project_cluster(platform, namespace, &kept).await?;
            ensure!(
                common::capture::paused(env, &mut database.connection, &original.name).await? == original,
                "plain delete changed the reader Deployment, publication, position or registration"
            );
            let code: String =
                sqlx::query_scalar("SELECT code::text FROM inventory.widget WHERE id = $1::uuid")
                    .bind(&widget)
                    .fetch_one(&mut database.connection)
                    .await
                    .with_context(|| format!("read widget {widget} on retained Cluster {kept}"))?;
            ensure!(code == "standard", "widget {widget} retained code {code:?}");
            Ok(())
        };
        within(
            OBSERVE_DEADLINE,
            "observe retained resources and data",
            retained,
        )
        .await?;
        within(
            OBSERVE_DEADLINE,
            "probe product access after plain delete",
            probe_project_primary(env, &kept, "timeout"),
        )
        .await?;

        env.apply().await.context("apply the same environment file again")?;
        let after_apply = async {
            let active = active_project_cluster(platform, &env.triple).await?;
            ensure!(active == kept, "apply replaced the retained Cluster");
            wait_cluster_ready(&clusters, &active).await?;
            ensure!(common::capture::observe(env).await? == original, "apply replaced retained capture");
            require_present(&clusters, &kept).await
        };
        within(
            OBSERVE_DEADLINE,
            "observe the reactivated Cluster",
            after_apply,
        )
        .await?;

        env.deploy(&fixture(), FIXTURE)
            .await
            .context("redeploy the fixture in the reactivated project")?;
        let org = &env.org;
        let (_, bearer) = common::request::caller(
            org, &env.triple, &env.file, "resumed", "Resumed fixture writer",
        ).await?;
        let resumed = Routes::for_app(env, FIXTURE, bearer)?;
        within(
            OBSERVE_DEADLINE,
            "observe a CDC publication before restarting pods",
            require_update_event(env, &resumed, &widget, "resume", "resumed"),
        ).await?;
        run(platform.env_create_command(&env.file))
            .await
            .context("provision the same environment again")?;
        let (command, _) = platform.org_create_command(&org.name);
        run(command).await.context("install the same org again")?;

        let client = &platform.client;
        let old = delete_host(client, env, None).await?;
        wait_host_restarted(client, env, &old).await?;
        // The new host reads the mounted data user.creds at startup before it can serve workflow.list.
        let status = within(
            CALL_DEADLINE,
            "list fixture workflows through web",
            workflow_list_status(env, &org.token().await?),
        )
        .await?;
        ensure!(status == StatusCode::OK, "listing fixture workflows answered {status}");

        // org_install.rs::OrgInstaller::reload_control starts a new control pod
        // that mounts wamn-control-db and waits for the rollout.
        let triple = &env.triple;
        let listed = within(
            CALL_DEADLINE,
            "list the project's environments through control",
            control(org, "env.list", serde_json::json!({"project": triple.project})),
        )
        .await?;
        let environments = listed["envs"].as_array().context("no environment list")?;
        ensure!(
            environments.iter().any(|entry| entry["name"] == triple.env.as_str()),
            "control did not list {} for {}",
            triple.env,
            triple.project
        );
        // The retained database already contains the fixture role and grants.
        let (_, bearer) = common::request::caller(
            org,
            triple,
            &env.file,
            "reactivated",
            "Reactivated fixture writer",
        )
        .await
        .context("authorize a fixture writer in the reactivated project")?;
        let routes = Routes {
            endpoint: app.routes.endpoint.clone(),
            host: app.routes.host.clone(),
            bearer,
            client: app.routes.client.clone(),
        };
        require_version(&routes, &widget, Version::One).await?;
        within(
            OBSERVE_DEADLINE,
            "observe a CDC publication after reinstall",
            require_cdc_publication(env, &routes),
        )
        .await?;
        Ok(())
    }
}

async fn require_cdc_publication(env: &Env, routes: &Routes) -> anyhow::Result<()> {
    let triple = &env.triple;
    let client = &env.org.cluster.client;
    let namespace = env.namespace();
    let deployments = Api::<Deployment>::namespaced(client.clone(), &namespace);
    let reader = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
    let spec = deployments
        .get(&reader)
        .await?
        .spec
        .context("CDC reader deployment spec")?;
    let selector = Selector::try_from(spec.selector)?;
    let pods = Api::<Pod>::namespaced(client.clone(), &namespace);
    let params = ListParams::default().labels_from(&selector);
    // A new pod must open NATS with the credential mounted after the chart reruns.
    pods.delete_collection(&DeleteParams::default(), &params)
        .await?;
    until(
        OBSERVE_DEADLINE,
        "the replacement CDC reader is ready",
        || async {
            Ok(pods
                .list(&params)
                .await?
                .items
                .iter()
                .any(|pod| pod.metadata.deletion_timestamp.is_none() && ready(pod))
                .then_some(()))
        },
    )
    .await?;

    let (_forward, messages) = capture_messages(env).await?;
    let widget = create_widget_with_code(routes, "priority").await?;
    require_widget_event(messages, &widget, Op::Insert).await
}

async fn require_update_event(
    env: &Env,
    routes: &Routes,
    widget: &str,
    request_id: &str,
    note: &str,
) -> anyhow::Result<()> {
    let (_forward, messages) = capture_messages(env).await?;
    // This is the first edit of the original widget after creation.
    let updated = routes
        .post(
            "/widget/update",
            serde_json::json!({
                "request_id": request_id,
                "id": widget,
                "expected_edit_version": 1,
                "change": {"code": "standard", "maker_id": null, "note": note}
            }),
        )
        .await?;
    ensure!(
        updated.get("value").is_some(),
        "retained widget update failed: {updated}"
    );
    require_widget_event(messages, widget, Op::Update).await
}

async fn require_widget_event(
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

async fn probe_project_primary(env: &Env, project: &str, expected: &str) -> anyhow::Result<()> {
    const POSTGRES: u16 = 5432;
    let triple = &env.triple;
    let namespace = &wamn_registry::name::env_key(&triple.org, &triple.env);
    let client = &env.org.cluster.client;
    let selector = format!("cnpg.io/cluster={project},cnpg.io/instanceRole=primary");
    let primary = Api::<Pod>::namespaced(client.clone(), namespace)
        .list(&ListParams::default().labels(&selector))
        .await
        .with_context(|| format!("list primary pods for Cluster {namespace}/{project}"))?
        .items
        .into_iter()
        .find(ready)
        .with_context(|| format!("Cluster {namespace}/{project} has no Ready primary"))?;
    let ip = primary
        .status
        .and_then(|status| status.pod_ip)
        .with_context(|| format!("Cluster {namespace}/{project} primary has no pod IP"))?
        .parse::<IpAddr>()
        .with_context(|| format!("parse the pod IP for Cluster {namespace}/{project} primary"))?;
    let address = SocketAddr::new(ip, POSTGRES);
    let image = probe_image(client, namespace, project).await?;
    let group = name::env_host_name(&triple.org, &triple.env);
    let selector = name::host_selector(&group);
    let (group_label, group_name) = selector.split_once('=').context("host group selector")?;
    let labels = BTreeMap::from([
        ("wasmcloud.com/name".into(), "hostgroup".into()),
        (group_label.to_owned(), group_name.to_owned()),
    ]);
    let template = probe_template(image, labels, [address]);
    let (exit, logs) =
        Box::pin(run_job(client, namespace, template, Duration::from_mins(2))).await?;
    ensure!(
        exit == 0,
        "{triple} probe to {address} exited {exit}: {logs}"
    );
    let prefix = format!("{ip} {POSTGRES} ");
    let mut lines = logs.lines();
    let result = lines
        .next()
        .and_then(|line| line.strip_prefix(&prefix))
        .with_context(|| format!("{triple} has no valid probe result for {address}: {logs}"))?;
    ensure!(
        result == expected,
        "{triple} probe to {address} expected {expected}, got {result}"
    );
    ensure!(
        lines.next().is_none(),
        "{triple} probe emitted extra results: {logs}"
    );
    Ok(())
}

common::journey! {
    async fn data_delete_removes_resources_kept_by_plain_delete() -> anyhow::Result<()> {
        let env = Org::create().await?.apply(FIXTURE).await?;
        env.deploy(&fixture(), FIXTURE).await.context("deploy the fixture")?;
        let clusters = project_api(&env, "postgresql.cnpg.io", "Cluster", "clusters");
        let certificates = project_api(
            &env,
            "cert-manager.io",
            "Certificate",
            "certificates",
        );
        let issuers = project_api(&env, "cert-manager.io", "Issuer", "issuers");
        let capture = async {
            let active = active_project_cluster(&env.org.cluster, &env.triple).await?;
            wait_cluster_ready(&clusters, &active).await?;
            let names = async |api: &Api<DynamicObject>| {
                release_objects(&env, api)
                    .await?
                    .into_iter()
                    .map(|object| {
                        object
                            .metadata
                            .name
                            .context("a project resource has no name")
                    })
                    .collect::<anyhow::Result<Vec<_>>>()
            };
            let certificate_names = names(&certificates).await?;
            let issuer_names = names(&issuers).await?;
            Ok([
                (clusters, vec![active]),
                (certificates, certificate_names),
                (issuers, issuer_names),
            ])
        };
        let resources = within(
            OBSERVE_DEADLINE,
            "capture the active project's resources",
            capture,
        )
        .await?;
        let captured = || {
            resources
                .iter()
                .flat_map(|(api, names)| names.iter().map(move |name| (api, name)))
        };

        plain_delete(&env).await?;
        let retained = async {
            require_no_active_project(&env).await?;
            for (api, name) in captured() {
                require_present(api, name).await?;
            }
            Ok(())
        };
        within(
            OBSERVE_DEADLINE,
            "observe kept resources before data delete",
            retained,
        )
        .await?;

        let coordinate = env.triple.to_string();
        let args = [
            "env",
            "deactivate-project",
            &coordinate,
            "--data",
            "--confirm",
            &coordinate,
        ];
        within(
            COMMAND_DEADLINE,
            "delete the kept project data",
            wamn(&env.org, &args),
        )
        .await?;
        let gone = captured().map(|(api, name)| async move {
            let waiting = format!("{}/{name} is gone", api.resource_url());
            let poll = until(OBSERVE_DEADLINE, &waiting, || async {
                Ok(api.get_opt(name).await?.is_none().then_some(()))
            });
            within(OBSERVE_DEADLINE, &waiting, poll).await
        });
        try_join_all(gone).await?;
        Ok(())
    }
}

async fn create_widget(routes: &Routes) -> anyhow::Result<String> {
    create_widget_with_code(routes, "standard").await
}

async fn create_widget_with_code(routes: &Routes, code: &str) -> anyhow::Result<String> {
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

async fn plain_delete(env: &Env) -> anyhow::Result<()> {
    let coordinate = env.triple.to_string();
    // The shared Drop also accepts a deployment that is already inactive.
    within(
        COMMAND_DEADLINE,
        "deactivate the project deployment",
        wamn(&env.org, &["env", "deactivate-project", &coordinate]),
    )
    .await?;
    Ok(())
}

async fn require_present(api: &Api<DynamicObject>, name: &str) -> anyhow::Result<()> {
    let path = api.resource_url();
    let object = api
        .get_metadata(name)
        .await
        .with_context(|| format!("read {path}/{name}"))?;
    ensure!(
        object.metadata.deletion_timestamp.is_none(),
        "{path}/{name} is being deleted"
    );
    Ok(())
}

async fn require_no_active_project(env: &Env) -> anyhow::Result<()> {
    let mut system = env.org.cluster.observe_system().await?;
    let triple = &env.triple;
    let active = wamn_env::registry::deployment::instance_suffix(&mut system.connection, triple)
        .await
        .with_context(|| format!("read registry deployment for {triple}"))?;
    ensure!(
        active.is_none(),
        "plain delete left an active deployment for {triple}: {active:?}"
    );
    Ok(())
}

fn project_api(env: &Env, group: &str, resource: &str, plural: &str) -> Api<DynamicObject> {
    let gvk = GroupVersionKind::gvk(group, "v1", resource);
    Api::namespaced_with(
        env.org.cluster.client.clone(),
        &env.namespace(),
        &ApiResource::from_gvk_with_plural(&gvk, plural),
    )
}

async fn release_objects(
    env: &Env,
    api: &Api<DynamicObject>,
) -> anyhow::Result<Vec<DynamicObject>> {
    let triple = &env.triple;
    let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    let mut list = api
        .list(&ListParams::default())
        .await
        .with_context(|| format!("list {} for {triple}", api.resource_url()))?;
    list.items.retain(|object| {
        object
            .metadata
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.get("meta.helm.sh/release-name"))
            == Some(&release)
    });
    ensure!(
        !list.items.is_empty(),
        "{} has no resources for release {release}",
        api.resource_url()
    );
    Ok(list.items)
}

async fn wait_cluster_ready(clusters: &Api<DynamicObject>, name: &str) -> anyhow::Result<()> {
    until(
        OBSERVE_DEADLINE,
        &format!("Cluster {name} is Ready"),
        || async {
            let cluster = clusters
                .get(name)
                .await
                .with_context(|| format!("read Cluster {name}"))?;
            Ok((cluster.metadata.deletion_timestamp.is_none()
                && common::host::condition(&cluster, "Ready") == Some("True"))
            .then_some(()))
        },
    )
    .await
}

async fn within<T>(
    deadline: Duration,
    action: &str,
    future: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    timeout(deadline, future)
        .await
        .with_context(|| format!("{action} within {deadline:?}"))?
        .with_context(|| action.to_owned())
}
