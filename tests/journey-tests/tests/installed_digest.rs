//! Capture follows successful deployments and the installed package digests.

mod common;

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::nats::capture_messages;
use futures_util::StreamExt as _;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::Value;
use wamn_event::{Op, SourceEvent};
use wamn_kubernetes::helm;
use wamn_package::manifest::PackageManifest;

use common::host::{FIXTURE as APP, FIXTURE_PACKAGE as PACKAGE};
use common::{Env, Org, run};

common::journey! {
    async fn a_failed_overlay_leaves_the_installed_base_publication() -> anyhow::Result<()> {
        let overlay = "platform-fixture-overlay";
        let app = common::App::prepare(&common::host::fixture(), APP).await?;
        let env = &app.env;
        common::host::reapply(env, |file| common::host::declare(file, overlay)).await?;
        let mut project = env.observe().await?;
        let base = installed_digest(&mut project.connection).await?;
        drop(project);
        common::inject_project_fault(env,
            "CREATE FUNCTION public.refuse_overlay() RETURNS event_trigger LANGUAGE plpgsql
              AS $$ BEGIN IF strpos(current_query(), 'ADD COLUMN overlay_note') > 0 THEN
                    RAISE EXCEPTION 'overlay migration fault'; END IF; END $$;
             CREATE EVENT TRIGGER refuse_overlay ON ddl_command_start
              WHEN TAG IN ('ALTER TABLE') EXECUTE FUNCTION public.refuse_overlay()"
        ).await?;
        let result = env.deploy(&common::request::fixture("platform_fixture_overlay"), overlay).await;
        ensure!(result.is_err(), "the fault must stop the overlay migration");

        let mut project = env.observe().await?;
        assert_eq!(installed_digest(&mut project.connection).await?, base);
        let overlay_installed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM catalog.package WHERE package_id = $1)",
        ).bind("platform_fixture_overlay").fetch_one(&mut project.connection).await?;
        assert!(!overlay_installed);
        expect_widget_event(&app).await
    }
}

async fn expect_widget_event(app: &common::App) -> anyhow::Result<()> {
    let env = &app.env;
    let (_forward, mut messages) = capture_messages(env).await?;
    let id = uuid::Uuid::now_v7().to_string();
    app.routes.create(&id, &id, &id, "standard").await?;
    tokio::time::timeout(Duration::from_mins(2), async {
        loop {
            let message = messages.next().await.context("source stream ended")??;
            let SourceEvent::Cdc(event) = SourceEvent::decode(&message.payload)?;
            if event.entity == "widget"
                && event.op == Op::Insert
                && event.new.is_some_and(|row| row["id"] == id)
            {
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await??;
    Ok(())
}

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_INSTALLED_DIGEST_A_SOURCE, env:WAMN_INSTALLED_DIGEST_B_SOURCE",
    async fn env_apply_preserves_publication_schemas_after_a_package_tag_moves() -> anyhow::Result<()> {
        let output_a = prepared_output("WAMN_INSTALLED_DIGEST_A_SOURCE")?;
        let output_b = prepared_output("WAMN_INSTALLED_DIGEST_B_SOURCE")?;
        let env = Org::create().await?.apply(APP).await?;
        let a = publish(&env, &output_a).await?;
        let manifest_a = inspect(&env, &a).await?;
        let version = manifest_a["package"]["version"].as_str().context("fixture version")?;
        let schemas_a = schemas(&manifest_a)?;
        assert!(!schemas_a.is_empty(), "A must declare a published schema");

        let mut deploy = env.org.command().await?;
        deploy
            .args(["deploy", "--release", &a, "--app", APP, "--env"])
            .arg(&env.file);
        run(deploy).await?;

        let b = publish(&env, &output_b).await?;
        let manifest_b = inspect(&env, &b).await?;
        assert_eq!(manifest_b["package"], manifest_a["package"]);
        let schemas_b = schemas(&manifest_b)?;
        assert!(
            schemas_a.is_subset(&schemas_b) && schemas_a != schemas_b,
            "B must add a published schema"
        );
        let outputs = &env.org.cluster.outputs;
        let (package_base, _) = wamn_registry::org_artifact_bases(&outputs.registry);
        let (registry, repository) = package_base.split_once('/').context("package repository")?;
        let tag = format!("{PACKAGE}-{version}");
        let request = hyper::Request::head(format!("http://{registry}/v2/{repository}/manifests/{tag}"))
            .header(
                hyper::header::ACCEPT,
                "application/vnd.oci.image.manifest.v1+json",
            )
            .body(http_body_util::Empty::<hyper::body::Bytes>::new())?;
        let tagged = Client::builder(TokioExecutor::new())
            .build_http()
            .request(request)
            .await?;
        ensure!(
            !tagged.status().is_client_error() && !tagged.status().is_server_error(),
            "package tag request failed with status {}",
            tagged.status()
        );
        assert_eq!(
            tagged
                .headers()
                .get("docker-content-digest")
                .context("digest of the package tag")?
                .to_str()?,
            b
        );

        let mut project = env.observe().await?;
        assert_eq!(installed_digest(&mut project.connection).await?, a);
        drop(project);

        let mut apply = env.org.command().await?;
        apply.args(["env", "apply", "--env"]).arg(&env.file);
        run(apply).await?;

        let triple = &env.triple;
        let release =
            wamn_registry::name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
        let namespace = env.namespace();
        let helm_namespace = helm::org_release_namespace(&namespace);
        let values = tokio::time::timeout(
            Duration::from_secs(60),
            helm::output(&[
                "get".as_ref(),
                "values".as_ref(),
                release.as_ref(),
                "--kubeconfig".as_ref(),
                outputs.kubeconfig.as_os_str(),
                "--kube-context".as_ref(),
                outputs.context.as_ref(),
                "--namespace".as_ref(),
                OsStr::new(&helm_namespace),
                "--output".as_ref(),
                "json".as_ref(),
            ]),
        )
        .await
        .with_context(|| format!("timed out reading Helm values for {helm_namespace}/{release}"))??;
        ensure!(values.status.success(), "read Helm values for {release}: {}", values.status);
        let mut values: Value = serde_json::from_slice(&values.stdout)?;
        let applied_schemas: BTreeSet<String> =
            serde_json::from_value(values["publication"]["schemas"].take())
                .context("read publication.schemas from the applied Helm values")?;
        assert_eq!(applied_schemas, schemas_a);

        let mut project = env.observe().await?;
        assert_eq!(installed_digest(&mut project.connection).await?, a);
        assert_eq!(publication_schemas(&env, &mut project.connection).await?, schemas_a);
        Ok(())
    }
}

async fn publication_schemas(
    env: &Env,
    project: &mut sqlx::PgConnection,
) -> anyhow::Result<BTreeSet<String>> {
    let triple = &env.triple;
    let mut system = env.org.cluster.observe_system().await?;
    let instance = wamn_env::registry::deployment::instance_suffix(&mut system.connection, triple)
        .await?
        .context("the project has no active deployment")?;
    let publication =
        wamn_registry::name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    Ok(sqlx::query_scalar(
        "SELECT n.nspname::text FROM pg_publication_namespace pn
         JOIN pg_namespace n ON n.oid = pn.pnnspid
         JOIN pg_publication p ON p.oid = pn.pnpubid WHERE p.pubname = $1",
    )
    .bind(&publication)
    .fetch_all(project)
    .await?
    .into_iter()
    .collect())
}

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_CAPTURE_DISABLED_SOURCE",
    async fn interrupted_deploy_keeps_the_capture_position() -> anyhow::Result<()> {
        let app = common::App::prepare(&common::host::fixture(), APP).await?;
        let env = &app.env;
        let disabled = publish(env, &prepared_output("WAMN_CAPTURE_DISABLED_SOURCE")?).await?;
        let mut project = env.observe().await?;
        let position = "SELECT slot_name::text, active_pid, confirmed_flush_lsn::text
                        FROM pg_replication_slots WHERE database = current_database() AND plugin = 'pgoutput'";
        let (name, pid, confirmed): (String, i32, String) = sqlx::query_as(position)
            .fetch_one(&mut project.connection).await?;
        common::inject_project_fault(env,
            "CREATE FUNCTION public.interrupt_deploy() RETURNS trigger LANGUAGE plpgsql
             AS $$ BEGIN PERFORM pg_terminate_backend(pg_backend_pid()); RETURN NULL; END $$;
             CREATE TRIGGER interrupt_deploy BEFORE INSERT ON platform.number_sequence
             FOR EACH STATEMENT EXECUTE FUNCTION public.interrupt_deploy()"
        ).await?;
        let mut deploy = env.org.command().await?;
        deploy.args(["deploy", "--release", &disabled, "--app", APP, "--env"]).arg(&env.file);
        ensure!(run(deploy).await.is_err(), "the interruption must stop deployment");
        assert_eq!(installed_digest(&mut project.connection).await?, disabled);
        let retained: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_replication_slots WHERE slot_name=$1 AND active_pid=$2
               AND confirmed_flush_lsn >= $3::text::pg_lsn AND invalidation_reason IS NULL)",
        ).bind(name).bind(pid).bind(confirmed).fetch_one(&mut project.connection).await?;
        assert!(retained);
        expect_widget_event(&app).await
    }
}

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_INSTALLED_DIGEST_B_SOURCE",
    async fn a_new_table_publishes_rows_written_by_its_migration() -> anyhow::Result<()> {
        let env = Org::create().await?.apply(APP).await?;
        env.deploy(&common::host::fixture(), APP).await?;
        expect_migration_event(&env).await
    }
}

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_INSTALLED_DIGEST_B_SOURCE",
    async fn first_activation_publishes_migration_inserts() -> anyhow::Result<()> {
        let env = Org::create().await?.apply(APP).await?;
        expect_migration_event(&env).await
    }
}

async fn expect_migration_event(env: &Env) -> anyhow::Result<()> {
    let digest = publish(env, &prepared_output("WAMN_INSTALLED_DIGEST_B_SOURCE")?).await?;
    let (_forward, mut messages) = capture_messages(env).await?;
    let mut deploy = env.org.command().await?;
    deploy
        .args(["deploy", "--release", &digest, "--app", APP, "--env"])
        .arg(&env.file);
    run(deploy).await?;
    tokio::time::timeout(Duration::from_mins(2), async {
        loop {
            let message = messages.next().await.context("source stream ended")??;
            let SourceEvent::Cdc(event) = SourceEvent::decode(&message.payload)?;
            if event.entity == "migration_entry" && event.op == Op::Insert {
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await?
}

common::journey! {
    async fn schema_reset_restores_reader_access() -> anyhow::Result<()> {
        let env = Org::create().await?.prepare_env(APP).await?;
        env.org.create_env(&env.file).await?;
        common::host::reapply(&env, |file| file["disposable"] = true.into()).await?;
        env.deploy(&common::host::fixture(), APP).await?;
        let mut reset = env.org.command().await?;
        let project = env.triple.project.as_str();
        reset.args(["schema", "reset", "--project", project, "--confirm", project, "--env"]).arg(&env.file);
        run(reset).await?;
        let mut observed = env.observe().await?;
        let readable: bool = sqlx::query_scalar(
            "SELECT has_schema_privilege('wamn_cdc', 'inventory', 'USAGE')
                AND has_table_privilege('wamn_cdc', 'inventory.wamn_entity', 'SELECT')
                AND has_table_privilege('wamn_cdc', 'inventory.wamn_cdc_exclusion', 'SELECT')"
        ).fetch_one(&mut observed.connection).await?;
        assert!(readable);
        Ok(())
    }
}

fn prepared_output(export: &str) -> anyhow::Result<PathBuf> {
    let source = std::env::var_os(export)
        .map(PathBuf::from)
        .with_context(|| {
            format!("{export} is missing; use the exports from cargo xtask prepare-tests")
        })?;
    let output = wamn_build_output::output_root(&source);
    wamn_build_output::fingerprint::read(&output)
        .with_context(|| format!("read the prepared build for {export}"))?;
    Ok(output)
}

async fn publish(env: &Env, output: &Path) -> anyhow::Result<String> {
    let mut publish = env.org.command().await?;
    publish.arg("publish").arg(output);
    Ok(run(publish).await?.trim().to_owned())
}

async fn inspect(env: &Env, digest: &str) -> anyhow::Result<Value> {
    let mut inspect = env.org.command().await?;
    inspect.args(["inspect", digest]);
    Ok(serde_json::from_str(&run(inspect).await?)?)
}

fn schemas(manifest: &Value) -> anyhow::Result<BTreeSet<String>> {
    let manifest: PackageManifest<Value> = serde_json::from_value(manifest.clone())?;
    Ok(
        wamn_package::package_schema::publication_schemas([&manifest])
            .into_iter()
            .map(|schema| schema.to_string())
            .collect(),
    )
}

async fn installed_digest(connection: &mut sqlx::PgConnection) -> anyhow::Result<String> {
    Ok(
        sqlx::query_scalar("SELECT artifact_digest FROM catalog.package WHERE package_id = $1")
            .bind(PACKAGE)
            .fetch_one(connection)
            .await?,
    )
}
