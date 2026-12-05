//! Environment apply preserves the deployed publication schemas after a package tag moves.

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

use common::host::{FIXTURE as APP, FIXTURE_PACKAGE as PACKAGE};
use common::{Env, Org, run};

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
        assert!(!schemas_a.is_empty(), "A must declare a publication schema");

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
            "B must add a publication schema"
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
        let mut system = env.org.cluster.observe_system().await?;
        let instance =
            wamn_env::registry::deployment::instance_suffix(&mut system.connection, triple)
                .await?
                .context("the project has no active deployment")?;
        let publication =
            wamn_registry::name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
        let published: Vec<String> = sqlx::query_scalar(
            "SELECT n.nspname::text FROM pg_publication p
             JOIN pg_publication_namespace pn ON pn.pnpubid = p.oid
             JOIN pg_namespace n ON n.oid = pn.pnnspid
             WHERE p.pubname = $1",
        )
        .bind(&publication)
        .fetch_all(&mut project.connection)
        .await?;
        assert_eq!(published.into_iter().collect::<BTreeSet<_>>(), schemas_a);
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
    manifest["models"]
        .as_object()
        .context("package models")?
        .values()
        .map(|model| Ok(model["schema"].as_str().context("model schema")?.to_owned()))
        .collect()
}

async fn installed_digest(connection: &mut sqlx::PgConnection) -> anyhow::Result<String> {
    Ok(
        sqlx::query_scalar("SELECT artifact_digest FROM catalog.package WHERE package_id = $1")
            .bind(PACKAGE)
            .fetch_one(connection)
            .await?,
    )
}
