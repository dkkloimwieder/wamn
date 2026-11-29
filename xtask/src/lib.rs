//! Repository tasks and platform publication.

mod journey_cluster;
#[path = "../../tests/journeys/support/cluster.rs"]
mod journey_support;
mod kind;
mod machete;
mod netsuite;
mod platform;
mod preflight;
mod prepare_tests;
mod process;
mod submodule_pins;
mod tasks;
mod test_changes;

use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};

/// Repository task arguments.
#[derive(Debug, Parser)]
#[command(name = "cargo xtask")]
pub struct Args {
    #[command(subcommand)]
    command: Task,
}

#[derive(Debug, Subcommand)]
enum Task {
    /// Own and reap the descendants of one task command.
    #[command(hide = true)]
    Supervise {
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<std::ffi::OsString>,
    },
    /// Refuse undeclared or backward submodule pins.
    SubmodulePins {
        #[arg(default_value = "main")]
        main_ref: String,
    },
    /// Run the two NetSuite operator workflows with private credentials.
    NetsuiteLive(netsuite::Args),
    /// Build complete package artifacts.
    BuildPackage {
        #[arg(required = true)]
        packages: Vec<PathBuf>,
        #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
        database_url: Option<String>,
        /// Recreate the committed SQL describe evidence from PostgreSQL.
        #[arg(long, requires = "database_url", conflicts_with = "check_describe")]
        refresh_describe: bool,
        /// Compare committed SQL describe evidence with PostgreSQL.
        #[arg(long, requires = "database_url")]
        check_describe: bool,
    },
    /// Build one component through the shared guest compiler.
    BuildComponent { manifest: PathBuf },
    /// Build application fixtures and print the paths that tests need.
    PrepareTests,
    /// Print guest compiler flags.
    GuestRustflags,
    /// Build, push, and stamp one platform chart.
    BuildPlatform(platform::Args),
    /// Write the two platform UI OpenAPI documents.
    PlatformUiOpenapi,
    /// Require a passing, nonempty libtest result.
    RequireTestResult(process::TestArgs),
    /// Print Cargo test commands for packages affected by a Git diff.
    TestChanges {
        #[arg(long)]
        base: String,
    },
    /// Run formatting, Clippy, dependency, and environment schema checks.
    RepoLint(tasks::RunArgs),
    /// Generate or check the authored environment JSON Schema.
    EnvSchema {
        #[arg(long)]
        check: bool,
    },
    /// Check both workspaces for unused dependencies.
    Machete,
    /// Compile each package without other members' features.
    CompilePackagesAlone { manifest: Option<PathBuf> },
    /// Run the HTTP component contract tests.
    ContractDiff(tasks::RunArgs),
    /// Run the upstream release acceptance tests.
    WasmcloudReleaseTests(tasks::UpstreamArgs),
    /// Create or reuse the local kind cluster and its OCI registry.
    KindClusterCreate,
    /// Render the charts, then check their images, arguments, and a server dry run on kind.
    Preflight(preflight::Args),
    /// Install the local kind platform for journey tests and write their outputs file.
    JourneyCluster(journey_cluster::Args),
    /// Delete a disposable kind cluster and inspect its resources.
    KindClusterDelete { cluster: String },
    /// Print the environment for an isolated checkout.
    LaneStart {
        #[arg(long)]
        print_env: bool,
        worktree: PathBuf,
    },
    /// Build native debug programs with Cranelift.
    Cranelift {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        arguments: Vec<String>,
    },
}

/// Execute one repository task.
pub async fn run(args: Args) -> anyhow::Result<()> {
    let root = root();
    match args.command {
        Task::Supervise { command } => std::process::exit(process::supervise(&command).await?),
        Task::SubmodulePins { main_ref } => submodule_pins::run(&root, &main_ref),
        Task::NetsuiteLive(args) => netsuite::run(&args).await,
        Task::BuildPackage {
            packages,
            database_url,
            refresh_describe,
            check_describe,
        } => {
            let describe = wamn_build::DescribeMode::from_options(
                database_url.as_deref(),
                refresh_describe,
                check_describe,
            )?;
            for package in packages {
                let output = wamn_build::default_output_root(&package);
                let built = wamn_build::build_package(&wamn_build::BuildRequest::new(
                    &package, &output, describe,
                ))
                .await?;
                println!(
                    "{} {} {}",
                    built.package.id, built.package.version, built.manifest_digest
                );
            }
            Ok(())
        }
        Task::BuildComponent { manifest } => {
            println!(
                "{}",
                wamn_build::build_component(&root, &manifest)
                    .await?
                    .display()
            );
            Ok(())
        }
        Task::PrepareTests => prepare_tests::run(&root).await,
        Task::GuestRustflags => {
            println!("{}", guest_rustflags(&root).await?);
            Ok(())
        }
        Task::BuildPlatform(args) => platform::run(args).await,
        Task::PlatformUiOpenapi => platform::write_ui_openapi(&root),
        Task::RequireTestResult(args) => process::require(&std::env::current_dir()?, &args).await,
        Task::TestChanges { base } => test_changes::run(&root, &base),
        Task::RepoLint(args) => tasks::lint(&root, args.mode).await,
        Task::EnvSchema { check } => env_schema(&root, check),
        Task::Machete => machete::run(&root).await,
        Task::CompilePackagesAlone { manifest } => {
            tasks::packages(&root, manifest.as_deref()).await
        }
        Task::ContractDiff(args) => tasks::contract(&root, args.mode).await,
        Task::WasmcloudReleaseTests(args) => tasks::upstream(&root, &args).await,
        Task::KindClusterCreate => kind::create_cluster(&root).await.map(drop),
        Task::Preflight(args) => preflight::run(&root, args).await,
        Task::JourneyCluster(args) => journey_cluster::run(&root, args).await,
        Task::KindClusterDelete { cluster } => tasks::delete_cluster(&root, &cluster).await,
        Task::LaneStart {
            print_env,
            worktree,
        } => tasks::lane(&worktree, print_env).await,
        Task::Cranelift { arguments } => tasks::cranelift(&root, &arguments).await,
    }
}

fn env_schema(root: &Path, check: bool) -> anyhow::Result<()> {
    use anyhow::Context as _;

    let path = root.join("crates/env/env.schema.json");
    let generated = wamn_env::env::document::schema_json()?;
    if check {
        let committed = std::fs::read_to_string(&path)
            .with_context(|| format!("read environment schema {}", path.display()))?;
        anyhow::ensure!(
            committed == generated,
            "environment schema is stale. Run cargo xtask env-schema"
        );
    } else {
        std::fs::write(&path, generated)
            .with_context(|| format!("write environment schema {}", path.display()))?;
    }
    Ok(())
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the repository")
        .to_owned()
}

async fn guest_rustflags(root: &Path) -> anyhow::Result<String> {
    wamn_build::guest_rustflags(root).await
}
