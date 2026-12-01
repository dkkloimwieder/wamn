//! Environment apply preserves the deployed publication schemas after a package tag moves.

mod common;

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::Value;
use wamn_kubernetes::helm;
use wamn_test_infrastructure::containers::start_postgres;

use common::cluster::OUTPUTS;
use common::host::{FIXTURE as APP, FIXTURE_PACKAGE as PACKAGE};
use common::{Env, Org, run};

common::journey! {
    "requires: cluster, docker, bin:helm, bin:cargo",
    async fn env_apply_preserves_publication_schemas_after_a_package_tag_moves() -> anyhow::Result<()> {
        let org = Org::create().await?;
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()?;
        let scratch = tempfile::tempdir_in(repository.join(OUTPUTS))?;
        // Match the repository layout so the fixture can use its relative WIT paths.
        let workspace = scratch.path().join("apps");
        fs::create_dir(&workspace)?;
        fs::copy(
            repository.join("rust-toolchain.toml"),
            scratch.path().join("rust-toolchain.toml"),
        )?;
        let source = workspace.join(PACKAGE);
        let mut copy = std::process::Command::new("cp");
        copy.arg("-R")
            .arg(common::request::fixture(PACKAGE))
            .arg(&source);
        run(copy).await?;
        prepare_guest_workspace(&repository, &workspace).await?;

        let manifest = source.join("wamn.k");
        let authored = fs::read_to_string(&manifest)?;
        let declaration = authored
            .lines()
            .find(|line| line.trim_start().starts_with("package = {"))
            .context("fixture has no package declaration")?;
        let (_, version) = declaration
            .split_once("version = \"")
            .context("fixture version")?;
        let (version, _) = version
            .split_once('"')
            .context("fixture version terminator")?;
        // This tag belongs to the test even on a reused registry.
        let version = format!("{version}-cdc.{}", org.name);
        let authored = authored.replacen(
            declaration,
            &format!("    package = {{id = \"{PACKAGE}\", version = \"{version}\"}}"),
            1,
        );
        fs::write(&manifest, &authored)?;

        let env = org.apply(APP).await?;
        let describe = start_postgres().await?;
        let a = publish(&env, &source, describe.admin_url()).await?;
        let schemas_a = schemas(&env, &a).await?;
        assert!(!schemas_a.is_empty(), "A must declare a publication schema");

        let mut deploy = env.org.command();
        deploy
            .args(["deploy", "--release", &a, "--app", APP, "--env"])
            .arg(&env.file);
        run(deploy).await?;

        fs::write(
            source.join("migrations/0003_digest_schema.sql"),
            include_str!("../fixtures/installed_digest/0003_digest_schema.sql"),
        )?;
        let models = "    models = {\n";
        ensure!(authored.contains(models), "fixture has no models block");
        fs::write(
            &manifest,
            authored.replacen(
                models,
                &format!(
                    "{models}{}",
                    include_str!("../fixtures/installed_digest/model.k")
                ),
                1,
            ),
        )?;
        let b = publish(&env, &source, describe.admin_url()).await?;
        drop(describe);
        let schemas_b = schemas(&env, &b).await?;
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

        let mut apply = env.org.command();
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

async fn prepare_guest_workspace(repository: &Path, workspace: &Path) -> anyhow::Result<()> {
    let apps = repository.join("apps");
    // The guest builder requires regular input files under the copied repository.
    let wit = workspace
        .parent()
        .context("guest workspace parent")?
        .join("wit");
    fs::create_dir(&wit)?;
    let mut copy = std::process::Command::new("cp");
    copy.arg("-R")
        .args(["wamn-node", "wamn-postgres"].map(|name| repository.join("wit").join(name)))
        .arg(&wit);
    run(copy).await?;

    let crates = workspace.join("crates");
    fs::create_dir(&crates)?;
    let mut copy = std::process::Command::new("cp");
    copy.arg("-R")
        .arg(apps.join("crates/guest"))
        .args(
            ["digest", "number-pattern", "scalar"].map(|name| repository.join("crates").join(name)),
        )
        .arg(&crates);
    run(copy).await?;

    let settings = fs::read_to_string(apps.join("Cargo.toml"))?;
    let (_, inherited) = settings
        .split_once("[workspace.lints.rust]")
        .context("app workspace settings")?;
    // The guest builder resolves every declared path, including unused dependencies.
    let inherited = inherited
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("wamn-routes =") && !line.starts_with("wamn-jsonata ="))
        .collect::<String>()
        .replace("path = \"../crates/", "path = \"crates/");
    let root_settings = fs::read_to_string(repository.join("Cargo.toml"))?;
    let sha2 = root_settings
        .lines()
        .find(|line| line.starts_with("sha2 = "))
        .context("the digest crate inherits sha2 from the root workspace")?;
    let inherited = inherited.replacen(
        "[workspace.dependencies]",
        &format!("[workspace.dependencies]\n{sha2}"),
        1,
    );
    let manifest = workspace.join("Cargo.toml");
    fs::write(
        &manifest,
        format!(
            "[workspace]\nresolver = \"2\"\nmembers = [\"{PACKAGE}/component\"]\n\n[workspace.lints.rust]{inherited}"
        ),
    )?;
    fs::copy(apps.join("Cargo.lock"), workspace.join("Cargo.lock"))?;
    // Cargo narrows the copied lockfile to the test workspace before wamn builds it.
    let mut cargo = std::process::Command::new("cargo");
    cargo
        .args([
            "metadata",
            "--offline",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(manifest)
        .stdout(Stdio::null());
    run(cargo).await?;
    Ok(())
}

async fn publish(env: &Env, source: &Path, describe_url: &str) -> anyhow::Result<String> {
    let mut build = env.org.command();
    build
        .args(["build", "--refresh-describe"])
        .arg(source)
        .env("DATABASE_URL", describe_url);
    run(build).await?;
    let mut publish = env.org.command();
    let workspace = source.parent().context("fixture workspace")?;
    publish
        .arg("publish")
        .arg(workspace.join("target/wamn").join(PACKAGE));
    Ok(run(publish).await?.trim().to_owned())
}

async fn schemas(env: &Env, digest: &str) -> anyhow::Result<BTreeSet<String>> {
    let mut inspect = env.org.command();
    inspect.args(["inspect", digest]);
    let manifest: Value = serde_json::from_str(&run(inspect).await?)?;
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
