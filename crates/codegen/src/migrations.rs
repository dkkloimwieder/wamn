//! Version checks for authored and generated migration directories.

use anyhow::{Context as _, ensure};
use std::collections::BTreeSet;
use std::{path::Path, process::Command};

use crate::build_database::{self, Migration};

pub(crate) const INPUT_VERSIONS_PREFIX: &str = "-- wamn-authored-migration-versions: ";

/// Refuse insertions below the immutable generated checkpoint, including uncommitted history.
pub(crate) async fn validate_history(root: &Path) -> anyhow::Result<()> {
    if !root.join("history").is_dir() {
        return Ok(());
    }
    let history = build_database::migration_directory(&root.join("history")).await?;
    let Some(latest) = history.iter().rfind(|migration| migration.up) else {
        return Ok(());
    };
    let inputs = latest
        .sql
        .as_str()
        .lines()
        .next()
        .and_then(|line| line.strip_prefix(INPUT_VERSIONS_PREFIX))
        .context("history migration has no authored version checkpoint")?;
    let mut versions: BTreeSet<i64> =
        serde_json::from_str(inputs).context("history migration input versions")?;
    versions.extend(history.iter().map(|migration| migration.version));
    validate_versions(
        &build_database::package_migrations(root).await?,
        &versions,
        root,
    )
}

/// Refuse additions below the highest version in an immutable source snapshot.
async fn validate_append(root: &Path, baseline: &Path) -> anyhow::Result<()> {
    let current = build_database::package_migrations(root).await?;
    let previous = build_database::package_migrations(baseline).await?;
    let versions = previous
        .iter()
        .map(|migration| migration.version)
        .collect::<BTreeSet<_>>();
    validate_versions(&current, &versions, root)
}

fn validate_versions(
    current: &[Migration],
    versions: &BTreeSet<i64>,
    root: &Path,
) -> anyhow::Result<()> {
    if let Some(highest) = versions.last() {
        for migration in current {
            ensure!(
                versions.contains(&migration.version) || migration.version > *highest,
                "new migration version {} in {} must exceed {highest}",
                migration.version,
                root.display()
            );
        }
    }
    Ok(())
}

/// Read the Git baseline used to enforce append-only source versions.
pub fn committed_tree(source: &Path) -> anyhow::Result<Vec<u8>> {
    let head = git_output(source, "rev-parse", &["--verify", "HEAD"])?;
    if !head.status.success() {
        return Ok(Vec::new());
    }
    let tree = git_output(
        source,
        "ls-tree",
        &["-rz", "HEAD", "--", "migrations", "history"],
    )?;
    ensure!(
        tree.status.success(),
        "cannot read committed migration sources"
    );
    Ok(tree.stdout)
}

/// Compare a frozen build input with the committed source, independent of build output.
pub(crate) async fn validate_committed(source: &Path, current: &Path) -> anyhow::Result<()> {
    let baseline = tempfile::tempdir()?;
    for entry in committed_tree(source)?
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let entry = std::str::from_utf8(entry).context("committed migration path is not UTF-8")?;
        let (object, path) = entry
            .split_once('\t')
            .context("invalid committed migration entry")?;
        let path = Path::new(path);
        if path.extension().is_none_or(|extension| extension != "sql") {
            continue;
        }
        let object = object
            .split_whitespace()
            .nth(2)
            .context("committed migration has no object")?;
        let bytes = git_output(source, "cat-file", &["blob", object])?;
        ensure!(
            bytes.status.success(),
            "cannot read committed migration blob"
        );
        let destination = baseline.path().join(path);
        std::fs::create_dir_all(destination.parent().context("committed migration parent")?)?;
        std::fs::write(destination, bytes.stdout)?;
    }
    validate_append(current, baseline.path()).await
}

fn git_output(
    source: &Path,
    subcommand: &str,
    args: &[&str],
) -> anyhow::Result<std::process::Output> {
    crate::command::output(
        Command::new("git")
            .arg("-C")
            .arg(source)
            .arg(subcommand)
            .args(args),
    )
    .with_context(|| format!("run git {subcommand}"))
}
