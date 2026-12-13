//! Environment apply preserves the deployed publication tables after a package tag moves.

mod common;

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::Value;
use wamn_kubernetes::helm;
use wamn_package::{
    manifest::PackageManifest,
    package_schema::{PublicationTable, captured_tables},
};

use common::host::{FIXTURE as APP, FIXTURE_PACKAGE as PACKAGE};
use common::{Env, Org, run};

common::journey! {
    async fn a_failed_overlay_leaves_the_installed_base_publication() -> anyhow::Result<()> {
        let overlay = "platform-fixture-overlay";
        let env = Org::create().await?.apply(overlay).await?;
        let triple = &env.triple;
        let mut system = env.org.cluster.observe_system().await?;
        let instance = wamn_env::registry::deployment::instance_suffix(&mut system.connection, triple)
            .await?.context("active project instance")?;
        let capture = wamn_registry::name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
        let readers = kube::Api::<k8s_openapi::api::apps::v1::Deployment>::namespaced(
            env.org.cluster.client.clone(), &env.namespace());
        let reader = wamn_registry::name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
        let ready_reader = async || -> anyhow::Result<String> {
            let deployment = readers.get(&reader).await?;
            ensure!(deployment.status.and_then(|s| s.ready_replicas) == Some(1), "capture reader is not ready");
            deployment.metadata.uid.context("reader UID")
        };
        let uid = ready_reader().await?;
        let mut empty = env.observe().await?;
        ensure!(publication_tables(&env, &mut empty.connection).await?.is_empty(), "new project published tables");
        let (oid, pid, position): (i64, i32, String) = sqlx::query_as(
            "SELECT p.oid::bigint, s.active_pid, s.confirmed_flush_lsn::text
             FROM pg_publication p JOIN pg_replication_slots s ON s.slot_name=p.pubname
             WHERE p.pubname=$1 AND NOT p.puballtables AND NOT p.pubtruncate AND s.active"
        ).bind(&capture).fetch_one(&mut empty.connection).await?;
        common::inject_project_fault(&env,
            "CREATE FUNCTION public.refuse_overlay() RETURNS event_trigger LANGUAGE plpgsql
              AS $$ BEGIN IF strpos(current_query(), 'ADD COLUMN overlay_note') > 0 THEN
                    RAISE EXCEPTION 'overlay migration fault'; END IF; END $$;
             CREATE EVENT TRIGGER refuse_overlay ON ddl_command_start
              WHEN TAG IN ('ALTER TABLE') EXECUTE FUNCTION public.refuse_overlay()"
        ).await?;
        drop(empty);
        let result = env.deploy(&common::request::fixture("platform_fixture_overlay"), overlay).await;
        ensure!(result.is_err(), "the fault must stop the overlay migration");

        let mut project = env.observe().await?;
        ensure!(ready_reader().await? == uid, "failed deploy replaced the reader");
        let continued: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_publication p JOIN pg_replication_slots s ON s.slot_name=p.pubname
             WHERE p.pubname=$1 AND p.oid::bigint=$2 AND s.active_pid=$3
             AND s.confirmed_flush_lsn >= $4::text::pg_lsn)"
        ).bind(&capture).bind(oid).bind(pid).bind(&position).fetch_one(&mut project.connection).await?;
        ensure!(continued, "first captured package lost the original publication or replication session");
        let base = installed_digest(&mut project.connection).await?;
        let overlay_installed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM catalog.package WHERE package_id = $1)",
        ).bind("platform_fixture_overlay").fetch_one(&mut project.connection).await?;
        assert!(!overlay_installed);
        let expected = tables(&inspect(&env, &base).await?)?;
        assert!(!expected.is_empty());
        assert_eq!(publication_tables(&env, &mut project.connection).await?, expected);
        Ok(())
    }
}

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_INSTALLED_DIGEST_A_SOURCE, env:WAMN_INSTALLED_DIGEST_B_SOURCE",
    async fn env_apply_preserves_publication_tables_after_a_package_tag_moves() -> anyhow::Result<()> {
        let output_a = prepared_output("WAMN_INSTALLED_DIGEST_A_SOURCE")?;
        let output_b = prepared_output("WAMN_INSTALLED_DIGEST_B_SOURCE")?;
        let env = Org::create().await?.apply(APP).await?;
        let a = publish(&env, &output_a).await?;
        let manifest_a = inspect(&env, &a).await?;
        let version = manifest_a["package"]["version"].as_str().context("fixture version")?;
        let tables_a = tables(&manifest_a)?;
        assert!(!tables_a.is_empty(), "A must declare a published table");

        let mut deploy = env.org.command().await?;
        deploy
            .args(["deploy", "--release", &a, "--app", APP, "--env"])
            .arg(&env.file);
        run(deploy).await?;

        let b = publish(&env, &output_b).await?;
        let manifest_b = inspect(&env, &b).await?;
        assert_eq!(manifest_b["package"], manifest_a["package"]);
        let tables_b = tables(&manifest_b)?;
        assert!(
            tables_a.is_subset(&tables_b) && tables_a != tables_b,
            "B must add a published table"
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
        let applied_tables: BTreeSet<PublicationTable> =
            serde_json::from_value(values["publication"]["tables"].take())
                .context("read publication.tables from the applied Helm values")?;
        assert_eq!(applied_tables, tables_a);

        let mut project = env.observe().await?;
        assert_eq!(installed_digest(&mut project.connection).await?, a);
        assert_eq!(publication_tables(&env, &mut project.connection).await?, tables_a);
        Ok(())
    }
}

async fn publication_tables(
    env: &Env,
    project: &mut sqlx::PgConnection,
) -> anyhow::Result<BTreeSet<PublicationTable>> {
    let triple = &env.triple;
    let mut system = env.org.cluster.observe_system().await?;
    let instance = wamn_env::registry::deployment::instance_suffix(&mut system.connection, triple)
        .await?
        .context("the project has no active deployment")?;
    let publication =
        wamn_registry::name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    sqlx::query_as::<_, (String, String)>(
        "SELECT schemaname::text, tablename::text FROM pg_publication_tables WHERE pubname = $1",
    )
    .bind(&publication)
    .fetch_all(project)
    .await?
    .into_iter()
    .map(|(schema, name)| {
        Ok(PublicationTable {
            schema: schema.parse()?,
            name: name.parse()?,
        })
    })
    .collect()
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

fn tables(manifest: &Value) -> anyhow::Result<BTreeSet<PublicationTable>> {
    let manifest: PackageManifest<Value> = serde_json::from_value(manifest.clone())?;
    Ok(captured_tables(&manifest).collect())
}

async fn installed_digest(connection: &mut sqlx::PgConnection) -> anyhow::Result<String> {
    Ok(
        sqlx::query_scalar("SELECT artifact_digest FROM catalog.package WHERE package_id = $1")
            .bind(PACKAGE)
            .fetch_one(connection)
            .await?,
    )
}
