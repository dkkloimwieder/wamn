//! Build application fixtures and the workflow and ingress guests.

use anyhow::{Context as _, Result, ensure};
use cargo_metadata::semver::{Prerelease, Version};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use wamn_build::{
    BuildMode, BuildRequest, DescribeMode, GuestTarget, default_output_root, package_output,
};

const PLATFORM_FIXTURE: &str = "platform_fixture";
const INVENTORY_PREVIOUS_REVISION: &str = "7fbd4dcd5";
const INVENTORY_EXPORT_DIGEST: &str = ".source-digest";

/// Find packages with a `wamn.k` in the guest workspace.
pub(super) fn apps(root: &Path) -> Result<Vec<PathBuf>> {
    let mut apps = Vec::new();
    for group in wamn_build_output::PACKAGE_DIRECTORIES {
        for entry in fs::read_dir(root.join("packages").join(group))? {
            let path = entry?.path();
            if wamn_build_output::is_authored(&path) {
                apps.push(path);
            }
        }
    }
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
        if id.as_str() == "edge_device" {
            let bundle = output_root.join("edge-device");
            if bundle.exists() {
                fs::remove_dir_all(&bundle)?;
            }
            wamn_release::release_package::edge_bundle::write(
                &wamn_component_admission::EngineComponentAdmission,
                &output,
                &source.root().join("grants.yaml"),
                &bundle,
            )?;
        }
        if id.as_str() == "https" {
            crate::https_values::https_values(&output)?;
        }
        eprintln!("Prepared {} at {}", id, output.display());
        built.insert(id);
    }

    let fixture = root.join("packages/fixtures").join(PLATFORM_FIXTURE);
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
    let single = ".capture-single";
    let mut capture_fixtures = Vec::new();
    for (directory, export, variant) in [
        (
            ".capture-filtered",
            Some("WAMN_CAPTURE_FILTERED_SOURCE"),
            "filtered",
        ),
        (single, None, "single"),
        (
            ".capture-disabled",
            Some("WAMN_CAPTURE_DISABLED_SOURCE"),
            "empty",
        ),
    ] {
        let version = Version {
            pre: Prerelease::new(&format!("capture-{timestamp}-{variant}"))?,
            ..fixture_version.clone()
        };
        let prepared = fixture_variant(
            &root.join(directory),
            root,
            &fixture,
            &fixture_version,
            &version,
            describe,
            |staged| {
                let manifest = staged.join("wamn.k");
                let mut source = fs::read_to_string(&manifest)?;
                let marker = if variant == "filtered" {
                    "        small_counter = manifest.Model(\"small_counter\", _schema) {"
                } else {
                    // Keep the handler exports but listen outside this capture test.
                    source = source
                        .replace(
                            "platform_fixture.wamn.cdc.counter.",
                            "other.wamn.cdc.counter.",
                        )
                        .replace("            cdc = \"excluded\"\n", "");
                    "            owner = \"platform_fixture\""
                };
                ensure!(
                    source.contains(marker),
                    "capture fixture has no matching model"
                );
                fs::write(
                    manifest,
                    source.replace(marker, &format!("{marker}\n            cdc = \"excluded\"")),
                )?;
                let fixtures = root.join("tests/journey-tests/fixtures/capture");
                if variant != "filtered" {
                    let migrations = staged.join("migrations");
                    let create = "0100_entry.sql";
                    fs::copy(fixtures.join(create), migrations.join(create))?;
                    if variant == "single" {
                        add_fixture_model(staged, &fixtures)?;
                    } else {
                        // Keep the history that the previous build generated for entry.
                        let history = root
                            .join(single)
                            .join("fixtures")
                            .join(PLATFORM_FIXTURE)
                            .join("history");
                        for file in fs::read_dir(history)? {
                            let file = file?;
                            fs::copy(file.path(), staged.join("history").join(file.file_name()))?;
                        }
                        let drop_entry = "0102_drop_entry.sql";
                        fs::copy(fixtures.join(drop_entry), migrations.join(drop_entry))?;
                    }
                }
                Ok(())
            },
        )
        .await
        .with_context(|| format!("prepare {variant} capture fixture"))?;
        if let Some(export) = export {
            capture_fixtures.push((export, prepared));
        }
    }
    let workflow = wamn_build::build_guest(
        root,
        &root.join("packages/Cargo.toml"),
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
    let ingress = wamn_build::build_guest(
        root,
        &root.join("packages/Cargo.toml"),
        "ingress",
        GuestTarget::WasiP2,
    )
    .await
    .context("build ingress component")?;
    ensure!(
        ingress.is_file(),
        "missing WAMN_INGRESS_COMPONENT at {}",
        ingress.display()
    );
    let previous_inventory = previous_inventory_source(root, timestamp)
        .await
        .context("prepare the previous inventory source")?;
    let exports = [
        ("WAMN_WORKFLOW_SERVICE_COMPONENT", workflow),
        ("WAMN_INGRESS_COMPONENT", ingress),
        ("WAMN_ROLLBACK_FIXTURE_SOURCE", fixture),
        ("WAMN_ROLLBACK_FIXTURE_NEXT_SOURCE", healthy_rollout),
        ("WAMN_ROLLBACK_FIXTURE_FAILED_SOURCE", failed_rollout),
        ("WAMN_INSTALLED_DIGEST_A_SOURCE", digest_a),
        ("WAMN_INSTALLED_DIGEST_B_SOURCE", digest_b),
        ("WAMN_INVENTORY_PREVIOUS_SOURCE", previous_inventory),
    ];
    let mut lines = Vec::new();
    for (name, path) in exports.into_iter().chain(capture_fixtures) {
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
    let cache = match std::env::var_os("XDG_CACHE_HOME").filter(|path| !path.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => std::env::home_dir().context("locate the user home directory")?.join(".cache"),
    };
    ensure!(cache.is_absolute(), "the inventory cache needs an absolute path");
    fs::create_dir_all(&cache).with_context(|| format!("create {}", cache.display()))?;
    let cache = cache.canonicalize().with_context(|| format!("resolve {}", cache.display()))?;
    ensure!(
        !cache.starts_with(&repository),
        "inventory staging directory must be outside the repository: {}", cache.display()
    );
    let checkout = wamn_digest::bytes_sha256(repository.as_os_str().as_encoded_bytes());
    let export_root = cache.join(format!("wamn-inventory-previous-{}", checkout.hex()));
    crate::journey_cluster::create_private_directory(&export_root)?;
    let lock_root = export_root.clone();
    let _lock = tokio::task::spawn_blocking(move || wamn_build_output::fingerprint::lock(&lock_root))
        .await??;
    let published = export_root.join(INVENTORY_PREVIOUS_REVISION);
    let package = published.join("apps/wamn_inventory");
    let output = wamn_build_output::output_root(&package);
    if wamn_build_output::fingerprint::read(&output).is_ok_and(|marker| {
        marker.outputs.keys().all(|relative| {
            wamn_build_output::fingerprint::read_artifact(&output, &marker, relative).is_ok()
        })
    })
        && fs::read_to_string(published.join(INVENTORY_EXPORT_DIGEST)).is_ok_and(|recorded| {
            inventory_export_digest(&published).is_ok_and(|actual| actual == recorded)
        })
    {
        eprintln!("Reused previous inventory at {}", package.display());
        return Ok(package);
    }

    let staging = tempfile::tempdir_in(&export_root)
        .with_context(|| format!("stage the previous inventory workspace in {}", export_root.display()))?;
    let directory = staging.path();
    let archive = directory.join("sources.tar");
    let status = Command::new("git")
        .current_dir(root)
        .args(["archive", "--format=tar", "-o"])
        .arg(&archive)
        .arg(INVENTORY_PREVIOUS_REVISION)
        // Keep both Cargo workspaces intact and omit certificate and key fixtures.
        .args([
            "--", ".cargo", "Cargo.toml", "Cargo.lock", "apps", "crates", "deploy/sql", "mise.toml",
            "rust-toolchain.toml", "services", "test-support", "tests", "wit", "xtask",
            ":(exclude,glob)**/*.pem",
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
    let target = tempfile::Builder::new().prefix("cargo-target-").tempdir_in(directory)
        .with_context(|| format!("create a Cargo build directory in {}", directory.display()))?;
    let staged_package = directory.join("apps/wamn_inventory");
    let executable = std::env::current_exe().context("locate xtask for the isolated inventory build")?;
    let status = Command::new(executable)
        .arg("build-previous-inventory")
        .arg(&staged_package)
        .arg(timestamp.to_string())
        .env("CARGO_TARGET_DIR", target.path())
        .env("TMPDIR", directory)
        .status().await.with_context(|| format!("build {}", staged_package.display()))?;
    ensure!(status.success(), "build {} exited with {status}", staged_package.display());
    let target_path = target.path().to_owned();
    target.close().with_context(|| format!("remove {}", target_path.display()))?;
    let digest = inventory_export_digest(directory)?;
    let stamp = directory.join(INVENTORY_EXPORT_DIGEST);
    fs::write(&stamp, digest).with_context(|| format!("write {}", stamp.display()))?;
    match fs::remove_dir_all(&published) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("remove {}", published.display())),
    }
    fs::rename(directory, &published)
        .with_context(|| format!("move {} to {}", directory.display(), published.display()))?;
    eprintln!("Prepared previous inventory at {}", package.display());
    Ok(package)
}

fn inventory_export_digest(root: &Path) -> Result<String> {
    ensure!(fs::symlink_metadata(root)?.is_dir(), "{} must be a directory", root.display());
    let stamp = root.join(INVENTORY_EXPORT_DIGEST);
    let build_output = root.join("apps/target");
    let mut directories = vec![root.to_owned()];
    let mut files = BTreeMap::new();
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(&directory).with_context(|| format!("read {}", directory.display()))? {
            let entry = entry?;
            let path = entry.path();
            if path == stamp || path == build_output {
                continue;
            }
            let file_type = entry.file_type().with_context(|| format!("inspect {}", path.display()))?;
            if file_type.is_dir() {
                directories.push(path);
            } else {
                ensure!(file_type.is_file(), "{} must be a regular file", path.display());
                let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
                files.insert(path.strip_prefix(root)?.to_owned(), wamn_digest::bytes_sha256(&bytes));
            }
        }
    }
    let digest = wamn_digest::canonical_json_sha256(&serde_json::to_value(files)?);
    Ok(format!("{INVENTORY_PREVIOUS_REVISION} {digest}"))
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
    // The old revision's evidence carries an older generator id, so refresh it.
    let database_url = std::env::var("DATABASE_URL")
        .context("set DATABASE_URL to build the previous inventory with PostgreSQL")?;
    let describe = DescribeMode::from_options(Some(&database_url), true, false)?;
    let request = BuildRequest::new(package, &output, describe);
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

    let packages = root.join("packages");
    let mut manifest: toml::Table = fs::read_to_string(packages.join("Cargo.toml"))?.parse()?;
    let component: toml::Table =
        fs::read_to_string(staged.join("component/Cargo.toml"))?.parse()?;
    let settings = manifest
        .get_mut("workspace")
        .and_then(toml::Value::as_table_mut)
        .context("read guest workspace settings")?;
    settings.insert(
        "members".to_owned(),
        toml::Value::Array(vec![toml::Value::String(format!(
            "fixtures/{PLATFORM_FIXTURE}/component"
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
        toml::Value::String("../packages/crates/guest".to_owned());
    fs::write(workspace.join("Cargo.toml"), toml::to_string(&manifest)?)?;
    fs::copy(packages.join("Cargo.lock"), workspace.join("Cargo.lock"))?;

    fs::create_dir_all(workspace.join("fixtures"))?;
    let variant = workspace.join("fixtures").join(PLATFORM_FIXTURE);
    if variant.is_dir() {
        fs::remove_dir_all(&variant)?;
    }
    fs::rename(&staged, &variant)?;
    // Prune the packages lock file to the single fixture before the locked build.
    let status = Command::new("cargo")
        .current_dir(workspace)
        .args(["metadata", "--offline", "--format-version", "1"])
        .stdout(std::process::Stdio::null())
        .status()
        .await
        .with_context(|| format!("reduce the lock file in {}", workspace.display()))?;
    ensure!(
        status.success(),
        "cargo metadata in {} exited with {status}",
        workspace.display()
    );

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
    add_fixture_model(staged, &fixtures)
}

fn add_fixture_model(staged: &Path, fixtures: &Path) -> Result<()> {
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
