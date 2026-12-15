//! Operator commands and repository checks.

use crate::process;
use anyhow::{Context as _, ensure};
use clap::{Args, ValueEnum};
use std::path::Path;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, Default, ValueEnum)]
pub enum Mode {
    #[default]
    Run,
    DryRun,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    #[arg(value_enum, default_value = "run")]
    pub mode: Mode,
}

pub fn describe(command: &Command) -> String {
    let command = command.as_std();
    let mut parts = Vec::new();
    let quote =
        |value: &std::ffi::OsStr| format!("'{}'", value.to_string_lossy().replace('\'', "'\\''"));
    parts.push(quote(command.get_program()));
    parts.extend(command.get_args().map(quote));
    parts.join(" ")
}

pub async fn step(command: &mut Command, mode: Mode) -> anyhow::Result<()> {
    if matches!(mode, Mode::DryRun) {
        println!("{}", describe(command));
    } else {
        process::execute(command).await?;
    }
    Ok(())
}

pub async fn lint(root: &Path, mode: Mode) -> anyhow::Result<()> {
    let mut failures = Vec::new();
    for manifest in ["Cargo.toml", "packages/Cargo.toml"] {
        let mut format = Command::new("cargo");
        format.current_dir(root).args([
            "fmt",
            "--manifest-path",
            manifest,
            "--all",
            "--",
            "--check",
        ]);
        if let Err(error) = step(&mut format, mode).await {
            failures.push(format!("{manifest}: {error:#}"));
        }
        let variants: &[&[&str]] = match manifest {
            "Cargo.toml" => &[&["--workspace", "--all-targets"]],
            "packages/Cargo.toml" => &[
                &["--workspace", "--all-targets"],
                &["--workspace", "--target", "wasm32-wasip2"],
            ],
            _ => unreachable!("known Cargo workspace"),
        };
        for args in variants {
            let mut command = Command::new("cargo");
            command
                .current_dir(root)
                .args(["clippy", "--manifest-path", manifest, "--locked"])
                .args(*args)
                .args(["--", "-D", "warnings"]);
            if let Err(error) = step(&mut command, mode).await {
                failures.push(format!("{manifest}: {error:#}"));
            }
        }
    }
    let mut deny = Command::new("cargo");
    deny.current_dir(root).args(["deny", "check", "bans"]);
    if let Err(error) = step(&mut deny, mode).await {
        failures.push(format!("{error:#}"));
    }
    if matches!(mode, Mode::Run) {
        if let Err(error) = crate::machete::run(root).await {
            failures.push(format!("{error:#}"));
        }
        if let Err(error) = crate::env_schema(root, true) {
            failures.push(format!("{error:#}"));
        }
    } else {
        println!("cargo xtask machete");
        println!("cargo xtask env-schema --check");
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

/// Return the cache key for a canonical checkout path.
pub(crate) fn checkout_key(worktree: &Path) -> String {
    let mut key = wamn_digest::bytes_sha256(worktree.as_os_str().as_encoded_bytes()).hex();
    key.truncate(16);
    key
}

pub async fn checkout_env(worktree: &Path, print_only: bool) -> anyhow::Result<()> {
    let worktree = worktree.canonicalize()?;
    ensure!(
        Path::new(
            process::output(&worktree, "git", &["rev-parse", "--show-toplevel"])
                .await?
                .trim()
        )
        .canonicalize()?
            == worktree,
        "use the worktree root"
    );
    if !print_only {
        let status = Command::new("git")
            .current_dir(&worktree)
            .args(["submodule", "update", "--init", "--recursive"])
            .stdout(std::io::stderr())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .status()
            .await
            .context("initialize submodules")?;
        ensure!(status.success(), "initialize submodules: {status}");
    }
    let key = checkout_key(&worktree);
    let home = std::env::var("HOME")?;
    println!(
        "export CARGO_TARGET_DIR='{}'\nexport WAMN_CHECKOUT_KEY='{key}'",
        format!("{home}/.cache/wamn-target/{key}").replace('\'', "'\\''")
    );
    Ok(())
}
