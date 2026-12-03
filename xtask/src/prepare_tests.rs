//! Build application fixtures and the workflow service.

use anyhow::{Context as _, Result, ensure};
use cargo_metadata::semver::{Prerelease, Version};
use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use wamn_build::{
    BuildMode, BuildRequest, DescribeMode, GuestTarget, default_output_root, package_output,
};

const PLATFORM_FIXTURE: &str = "platform_fixture";
const INVENTORY_PREVIOUS_REVISION: &str = "7fbd4dcd5";

/// The application roots: each directory under `apps/` with a `wamn.k`.
pub(super) fn apps(root: &Path) -> Result<Vec<PathBuf>> {
    let mut apps = std::fs::read_dir(root.join("apps"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    apps.retain(|path| path.join("wamn.k").is_file());
    apps.sort_unstable();
    Ok(apps)
}

pub(super) async fn run(root: &Path) -> Result<()> {
    let database_url = std::env::var("DATABASE_URL")
        .context("set DATABASE_URL to build the platform fixture variants with PostgreSQL")?;
    let describe = DescribeMode::from_options(Some(&database_url), true, false)?;
    let mut pending = VecDeque::new();
    for path in apps(root)? {
        let source = wamn_build::prepare_source(&path)
            .with_context(|| format!("read application {}", path.display()))?;
        pending.push_back(source);
    }
    let fixture_version = pending
        .iter()
        .find(|source| source.package().id.as_str() == PLATFORM_FIXTURE)
        .context("missing platform fixture source")?
        .package()
        .version
        .as_str()
        .parse::<Version>()
        .context("parse the platform fixture version")?;
    pending
        .make_contiguous()
        .sort_by_key(|source| !source.bases().is_empty());

    let mut built = BTreeSet::new();
    while !pending.is_empty() {
        let ready = pending.iter().position(|source| {
            source
                .bases()
                .values()
                .all(|base| built.contains(&base.package))
        });
        let Some(source) = ready.and_then(|index| pending.remove(index)) else {
            let waiting = pending
                .iter()
                .map(|source| source.package().id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::bail!("missing or cyclic application base dependencies for {waiting}");
        };
        let output_root = default_output_root(source.root());
        let request = BuildRequest::new(source.root(), &output_root, DescribeMode::Cached);
        let result = wamn_build::build_prepared(&request, &source, BuildMode::Published)
            .await
            .with_context(|| format!("build application {}", source.package().id))?;
        let id = result.package.id;
        let output = package_output(&output_root, &id);
        eprintln!("Prepared {} at {}", id, output.display());
        built.insert(id);
    }

    let fixture = root.join("apps").join(PLATFORM_FIXTURE);
    let patch = fixture_version
        .patch
        .checked_add(1)
        .context("platform fixture patch version overflow")?;
    let next_version = Version {
        patch,
        pre: Prerelease::EMPTY,
        ..fixture_version.clone()
    };
    let failed_version = Version {
        pre: Prerelease::new("failed-rollout")?,
        ..next_version.clone()
    };
    let healthy_rollout = fixture_variant(
        &root.join("target"),
        root,
        &fixture,
        &fixture_version,
        &next_version,
        describe,
        |staged| rollback_edits(staged, false),
    )
    .await
    .context("prepare the second rollback fixture build")?;
    let failed_rollout = fixture_variant(
        &root.join("evidence"),
        root,
        &fixture,
        &fixture_version,
        &failed_version,
        describe,
        |staged| rollback_edits(staged, true),
    )
    .await
    .context("prepare the failed rollback fixture build")?;

    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let digest_version = Version {
        pre: Prerelease::new(&format!("installed-digest-{timestamp}"))?,
        ..fixture_version.clone()
    };
    let digest_a = fixture_variant(
        &root.join(".installed-digest-a"),
        root,
        &fixture,
        &fixture_version,
        &digest_version,
        describe,
        |_| Ok(()),
    )
    .await
    .context("prepare the first installed-digest fixture build")?;
    let digest_b = fixture_variant(
        &root.join(".installed-digest-b"),
        root,
        &fixture,
        &fixture_version,
        &digest_version,
        describe,
        |staged| installed_digest_edits(root, staged),
    )
    .await
    .context("prepare the second installed-digest fixture build")?;
    let previous_inventory = previous_inventory_source(root, timestamp)
        .await
        .context("prepare the previous inventory source")?;
    let workflow = wamn_build::build_guest(
        root,
        &root.join("apps/Cargo.toml"),
        "workflow-service",
        GuestTarget::WasiP3,
    )
    .await
    .context("build workflow service component")?;
    ensure!(
        workflow.is_file(),
        "missing WAMN_WORKFLOW_SERVICE_COMPONENT at {}",
        workflow.display()
    );
    let exports = [
        ("WAMN_WORKFLOW_SERVICE_COMPONENT", workflow),
        ("WAMN_ROLLBACK_FIXTURE_SOURCE", fixture),
        ("WAMN_ROLLBACK_FIXTURE_NEXT_SOURCE", healthy_rollout),
        ("WAMN_ROLLBACK_FIXTURE_FAILED_SOURCE", failed_rollout),
        ("WAMN_INSTALLED_DIGEST_A_SOURCE", digest_a),
        ("WAMN_INSTALLED_DIGEST_B_SOURCE", digest_b),
        ("WAMN_INVENTORY_PREVIOUS_SOURCE", previous_inventory),
    ];
    let mut lines = Vec::new();
    for (name, path) in exports {
        let value = path.to_str().context("prepared path is not valid UTF-8")?;
        lines.push(format!("export {name}='{}'", value.replace('\'', "'\\''")));
    }
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

async fn previous_inventory_source(root: &Path, timestamp: u128) -> Result<PathBuf> {
    let repository = root.canonicalize().with_context(|| format!("resolve {}", root.display()))?;
    let temporary = ["/var/tmp", "/tmp"].into_iter()
        .filter_map(|path| Path::new(path).canonicalize().ok())
        .find(|path| !path.starts_with(&repository))
        .context("find a temporary directory outside the repository")?;
    let staging = tempfile::Builder::new().prefix("wamn-inventory-previous-").tempdir_in(&temporary)
        .with_context(|| format!("create the previous inventory workspace in {}", temporary.display()))?;
    let directory = staging.path().canonicalize()
        .with_context(|| format!("resolve staging directory {}", staging.path().display()))?;
    ensure!(
        !directory.starts_with(&repository),
        "inventory staging directory must be outside the repository: {}", directory.display()
    );
    let archive = directory.join("sources.tar");
    let status = Command::new("git")
        .current_dir(root)
        .args(["archive", "--format=tar", "-o"])
        .arg(&archive)
        .arg(INVENTORY_PREVIOUS_REVISION)
        .args([
            "apps/wamn_inventory", "apps/crates/guest", "apps/Cargo.toml", "apps/Cargo.lock",
            "crates/digest", "crates/scalar", "crates/number-pattern", "Cargo.toml",
            "wit/wamn-node", "wit/wamn-postgres", "rust-toolchain.toml",
        ])
        .status()
        .await
        .with_context(|| format!("archive {INVENTORY_PREVIOUS_REVISION} from {} to {}", root.display(), archive.display()))?;
    ensure!(status.success(), "git archive to {} exited with {status}", archive.display());
    let status = Command::new("tar")
        .current_dir(&directory)
        .arg("-xf")
        .arg(&archive)
        .status()
        .await
        .with_context(|| format!("extract {} into {}", archive.display(), directory.display()))?;
    ensure!(status.success(), "tar for {} exited with {status}", archive.display());
    fs::remove_file(&archive).with_context(|| format!("remove {}", archive.display()))?;
    let apps = directory.join("apps");
    let guest_manifest = apps.join("Cargo.toml");
    let mut manifest: toml::Table = fs::read_to_string(&guest_manifest)
        .with_context(|| format!("read {}", guest_manifest.display()))?
        .parse().with_context(|| format!("parse {}", guest_manifest.display()))?;
    let native_manifest = directory.join("Cargo.toml");
    let native: toml::Table = fs::read_to_string(&native_manifest)
        .with_context(|| format!("read {}", native_manifest.display()))?
        .parse().with_context(|| format!("parse {}", native_manifest.display()))?;
    fs::remove_file(&native_manifest).with_context(|| format!("remove {}", native_manifest.display()))?;

    // Build the pinned guest without staging the native workspace or its test fixtures.
    let mut members = vec!["wamn_inventory/component".into(), "crates/guest".into()];
    let workspace = manifest["workspace"].as_table_mut()
        .with_context(|| format!("read the workspace table in {}", guest_manifest.display()))?;
    let dependencies = workspace.get_mut("dependencies")
        .and_then(toml::Value::as_table_mut)
        .with_context(|| format!("read workspace dependencies in {}", guest_manifest.display()))?;
    dependencies.retain(|name, dependency| {
        dependency.get("path").is_none()
            || matches!(name, "wamn-guest" | "wamn-digest" | "wamn-scalar" | "wamn-number-pattern")
    });
    for crate_name in ["digest", "scalar", "number-pattern"] {
        let member = format!("crates/{crate_name}");
        let from = directory.join(&member);
        let to = apps.join(&member);
        fs::rename(&from, &to)
            .with_context(|| format!("move {} to {}", from.display(), to.display()))?;
        dependencies[&format!("wamn-{crate_name}")]["path"] = toml::Value::String(member.clone());
        members.push(toml::Value::String(member));
    }
    dependencies.insert("sha2".into(), native["workspace"]["dependencies"]["sha2"].clone());
    workspace.insert("members".into(), toml::Value::Array(members));
    let manifest = toml::to_string(&manifest).with_context(|| format!("encode {}", guest_manifest.display()))?;
    fs::write(&guest_manifest, manifest).with_context(|| format!("write {}", guest_manifest.display()))?;

    let package = apps.join("wamn_inventory");
    let executable = std::env::current_exe().context("locate xtask for the isolated inventory build")?;
    let status = Command::new(executable)
        .arg("build-previous-inventory")
        .arg(&package)
        .arg(timestamp.to_string())
        .env("CARGO_TARGET_DIR", directory.join("cargo-target"))
        .env("TMPDIR", &directory)
        .status().await.with_context(|| format!("build {}", package.display()))?;
    ensure!(status.success(), "build {} exited with {status}", package.display());
    let _ = staging.keep();
    eprintln!("Prepared previous inventory at {}", package.display());
    Ok(package)
}

pub(super) async fn build_previous_inventory(package: &Path, timestamp: u128) -> Result<()> {
    let authored = package.join("wamn.k");
    let mut version = wamn_build::prepare_source(package)
        .with_context(|| format!("read package {}", package.display()))?
        .package().version.as_str().parse::<Version>()?;
    let original = format!("version = \"{version}\"");
    version.pre = Prerelease::new(&format!("previous-{timestamp}"))?;
    let source = fs::read_to_string(&authored).with_context(|| format!("read {}", authored.display()))?;
    ensure!(source.matches(&original).count() == 1, "expected one {original} in {}", authored.display());
    fs::write(&authored, source.replace(&original, &format!("version = \"{version}\"")))
        .with_context(|| format!("write {}", authored.display()))?;
    let output = default_output_root(package);
    let request = BuildRequest::new(package, &output, DescribeMode::Cached);
    wamn_build::build_package(&request).await.with_context(|| format!("build {}", package.display()))?;
    Ok(())
}

async fn fixture_variant(
    workspace: &Path,
    root: &Path,
    fixture: &Path,
    base: &Version,
    version: &Version,
    describe: DescribeMode<'_>,
    edit: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    // Each workspace gives the same package ID its own build directory.
    fs::create_dir_all(workspace).with_context(|| format!("create {}", workspace.display()))?;
    let lock_root = workspace.to_owned();
    let _lock =
        tokio::task::spawn_blocking(move || wamn_build_output::fingerprint::lock(&lock_root))
            .await??;
    let staging = tempfile::tempdir_in(workspace)?;
    let staged = staging.path().join(PLATFORM_FIXTURE);
    let status = Command::new("cp")
        .arg("-R")
        .arg(fixture)
        .arg(&staged)
        .status()
        .await
        .context("copy the platform fixture")?;
    ensure!(
        status.success(),
        "copy {} failed: {status}",
        fixture.display()
    );

    let authored = staged.join("wamn.k");
    let source = fs::read_to_string(&authored)?;
    let original = format!("version = \"{base}\"");
    ensure!(
        source.matches(&original).count() == 1,
        "expected one declaration of {original} in {}",
        authored.display()
    );
    fs::write(
        &authored,
        source.replace(&original, &format!("version = \"{version}\"")),
    )?;

    edit(&staged)?;

    let apps = root.join("apps");
    let mut manifest: toml::Table = fs::read_to_string(apps.join("Cargo.toml"))?.parse()?;
    let component: toml::Table =
        fs::read_to_string(staged.join("component/Cargo.toml"))?.parse()?;
    let settings = manifest
        .get_mut("workspace")
        .and_then(toml::Value::as_table_mut)
        .context("read guest workspace settings")?;
    settings.insert(
        "members".to_owned(),
        toml::Value::Array(vec![toml::Value::String(format!(
            "{PLATFORM_FIXTURE}/component"
        ))]),
    );
    for section in ["dependencies", "package"] {
        settings
            .get_mut(section)
            .and_then(toml::Value::as_table_mut)
            .with_context(|| format!("read guest workspace {section}"))?
            .retain(|name, _| {
                component
                    .get(section)
                    .and_then(|table| table.get(name))
                    .and_then(|value| value.get("workspace"))
                    .and_then(toml::Value::as_bool)
                    == Some(true)
            });
    }
    settings
        .get_mut("dependencies")
        .and_then(|dependencies| dependencies.get_mut("wamn-guest"))
        .context("read platform fixture guest dependency")?["path"] =
        toml::Value::String("../apps/crates/guest".to_owned());
    fs::write(workspace.join("Cargo.toml"), toml::to_string(&manifest)?)?;
    fs::copy(apps.join("Cargo.lock"), workspace.join("Cargo.lock"))?;

    let variant = workspace.join(PLATFORM_FIXTURE);
    if variant.is_dir() {
        fs::remove_dir_all(&variant)?;
    }
    fs::rename(&staged, &variant)?;
    let output = default_output_root(&variant);
    let request = BuildRequest::new(&variant, &output, describe);
    let built = wamn_build::build_package(&request).await?;
    let version = version.to_string();
    ensure!(
        built.package.version.as_str() == version,
        "expected platform fixture version {version}, found {}",
        built.package.version
    );
    let output = package_output(&output, &built.package.id);
    eprintln!("Prepared platform fixture variant at {}", output.display());
    Ok(variant)
}

fn rollback_edits(staged: &Path, failed: bool) -> Result<()> {
    let handler = staged.join("component/src/widget.rs");
    let source = fs::read_to_string(&handler)?;
    let row = "|row| operation::row!(row, contract::ListRow)";
    ensure!(
        source.matches(row).count() == 1,
        "expected one widget list row conversion in {}",
        handler.display()
    );
    let source = source.replace(row, "include!(\"rollback_list_row.rs\")");
    let source = if failed {
        // Publication checks the platform import identity. The serving host links
        // the type, which deliberately requires a function it does not supply.
        let wit = staged.join("component/wit");
        fs::write(
            wit.join("rollout-failure.wit"),
            "package wasi:random@0.2.12;\ninterface rollout-fixture { probe: async func(); }\n",
        )?;
        let world = wit.join("authored.wit");
        let wit = fs::read_to_string(&world)?;
        fs::write(
            world,
            wit.replace(
                "world fixture {",
                "world fixture {\n  import wasi:random/rollout-fixture@0.2.12;",
            ),
        )?;
        let lib = staged.join("component/src/lib.rs");
        let lib_source = fs::read_to_string(&lib)?;
        fs::write(
            &lib,
            lib_source.replace(
                "\"wit/authored.wit\",",
                "\"wit/rollout-failure.wit\",\n        \"wit/authored.wit\",",
            ),
        )?;
        let list = "        widget::list(connection)\n";
        ensure!(
            source.matches(list).count() == 1,
            "expected one widget list call in {}",
            handler.display()
        );
        source.replace(
            list,
            "        crate::wasi::random::rollout_fixture::probe().await;\n        widget::list(connection)\n",
        )
    } else {
        source
    };
    fs::write(&handler, source)?;
    fs::write(
        handler.with_file_name("rollback_list_row.rs"),
        include_bytes!("../../tests/journey-tests/fixtures/rollback/list_row.rs"),
    )?;
    fs::write(
        staged.join("migrations/0100_rollout_fixture.sql"),
        include_bytes!("../../tests/journey-tests/fixtures/rollback/0100_rollout_fixture.sql"),
    )?;
    Ok(())
}

fn installed_digest_edits(root: &Path, staged: &Path) -> Result<()> {
    let fixtures = root.join("tests/journey-tests/fixtures/installed_digest");
    let mut copied_migration = false;
    for entry in fs::read_dir(&fixtures)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "sql") {
            let filename = path
                .file_name()
                .context("installed-digest migration name")?;
            fs::copy(&path, staged.join("migrations").join(filename))
                .with_context(|| format!("copy {}", path.display()))?;
            copied_migration = true;
        }
    }
    ensure!(
        copied_migration,
        "missing installed-digest migrations in {}",
        fixtures.display()
    );
    let model = fs::read_to_string(fixtures.join("model.k"))?;
    let manifest = staged.join("wamn.k");
    let authored = fs::read_to_string(&manifest)?;
    let models = "    models = {\n";
    ensure!(authored.contains(models), "fixture has no models block");
    fs::write(
        &manifest,
        authored.replacen(models, &format!("{models}{model}"), 1),
    )?;
    Ok(())
}
