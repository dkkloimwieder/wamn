//! Repository tasks and platform publication.

mod example_data;
mod inventory_bench;
mod inventory_example_data;
mod journey_cluster;
#[path = "../../tests/journey-tests/support/cluster.rs"]
mod journey_support;
mod kind;
mod machete;
mod netsuite;
mod platform;
mod preflight;
mod prepare_tests;
mod process;
mod tasks;
mod test_changes;
mod tracker_example_data;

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
    /// Call two NetSuite component operations with private credentials.
    NetsuiteLive(netsuite::Args),
    /// Load example data into a deployed inventory app.
    InventoryExampleData(inventory_example_data::Args),
    /// Measure inventory reads and single-row postings.
    InventoryBench(inventory_bench::Args),
    /// Load example data into a deployed issue tracker.
    TrackerExampleData(tracker_example_data::Args),
    /// Build application fixtures and print the paths that tests need.
    PrepareTests,
    /// Build the staged inventory source with the child's Cargo target directory.
    #[command(hide = true)]
    BuildPreviousInventory { package: PathBuf, timestamp: u128 },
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
    /// Create or reuse the local kind cluster and its OCI registry.
    KindClusterCreate,
    /// Render the charts, then check their images, arguments, and a server dry run on kind.
    Preflight(preflight::Args),
    /// Install the local kind platform for journey tests and write their outputs file.
    JourneyCluster(journey_cluster::Args),
    /// Prepare the operator inputs required before a journey creates an org or environment.
    JourneyInputs(journey_cluster::InputArgs),
    /// Print the environment for an isolated checkout.
    CheckoutEnv {
        #[arg(long)]
        print_env: bool,
        worktree: PathBuf,
    },
}

/// Execute one repository task.
pub async fn run(args: Args, registry_auth_file: Option<&Path>) -> anyhow::Result<()> {
    let root = root();
    match args.command {
        Task::Supervise { command } => std::process::exit(process::supervise(&command).await?),
        Task::NetsuiteLive(args) => netsuite::run(&args).await,
        Task::InventoryExampleData(args) => inventory_example_data::run(&args).await,
        Task::InventoryBench(args) => inventory_bench::run(&args).await,
        Task::TrackerExampleData(args) => tracker_example_data::run(&args).await,
        Task::PrepareTests => prepare_tests::run(&root).await,
        Task::BuildPreviousInventory { package, timestamp } => {
            prepare_tests::build_previous_inventory(&package, timestamp).await
        }
        Task::BuildPlatform(args) => platform::run(args, registry_auth_file).await,
        Task::PlatformUiOpenapi => platform::write_ui_openapi(&root),
        Task::RequireTestResult(args) => process::require(&std::env::current_dir()?, &args).await,
        Task::TestChanges { base } => test_changes::run(&root, &base),
        Task::RepoLint(args) => tasks::lint(&root, args.mode).await,
        Task::EnvSchema { check } => env_schema(&root, check),
        Task::Machete => machete::run(&root).await,
        Task::KindClusterCreate => kind::create_cluster(&root).await.map(drop),
        Task::Preflight(args) => preflight::run(&root, args, registry_auth_file).await,
        Task::JourneyCluster(args) => journey_cluster::run(&root, args, registry_auth_file).await,
        Task::JourneyInputs(args) => journey_cluster::prepare_inputs(args).await,
        Task::CheckoutEnv {
            print_env,
            worktree,
        } => tasks::checkout_env(&worktree, print_env).await,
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
