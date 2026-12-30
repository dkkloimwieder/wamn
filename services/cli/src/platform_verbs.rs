//! Thin platform command adapters.

use std::future::pending;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};

use anyhow::Context as _;
use clap::{Args, Subcommand, ValueEnum};
use tokio::signal::unix::{SignalKind, signal};
use wamn_kubernetes::Target;
use wamn_platform_install::{
    install::{Releases, SystemDatabase},
    platform_install::{app_chart_reference, registry_egress},
    release_chart::bundle,
};

/// Platform verbs exposed by the product command.
#[derive(Debug, Subcommand)]
pub enum ProductPlatformCommand {
    /// Install or upgrade the shared Kubernetes platform.
    Deploy(DeployArgs),
    /// Apply the installed platform bundle to all active environments.
    Rollout,
    /// Show system database backup and WAL archiving status.
    Status,
}

#[derive(Debug, Args)]
pub struct DeployArgs {
    /// Helm values for this installation.
    values: PathBuf,
    /// Prepared chart bundle directory or OCI digest.
    #[arg(long, env = "WAMN_RELEASE_CHART")]
    chart: PathBuf,
    /// Select the deploy step. The platform step includes enabled log collection.
    #[arg(long, value_enum)]
    only: Option<DeployChart>,
    /// Required when infrastructure creates the system Cluster. Restore uses systemDatabase.recovery.
    #[arg(long, value_enum)]
    system_database: Option<DatabaseChoice>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DatabaseChoice {
    New,
    Restore,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DeployChart {
    Infrastructure,
    Platform,
    Logs,
}

pub async fn run_product(
    command: ProductPlatformCommand,
    registry_auth_file: Option<&Path>,
) -> anyhow::Result<()> {
    match command {
        ProductPlatformCommand::Deploy(args) => {
            interruptible(pin!(deploy(&args, registry_auth_file)), None).await
        }
        ProductPlatformCommand::Status => {
            let target = Target::developer("platform")
                .await
                .map_err(|_| anyhow::anyhow!("cannot open the Kubernetes context"))?;
            let backup = wamn_env::status::system_backup_status(&target).await;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({"backup": backup}))?
            );
            anyhow::ensure!(backup.problem.is_none(), "system database backup problem");
            Ok(())
        }
        ProductPlatformCommand::Rollout => {
            let ca_paths = crate::package_verbs::registry_ca_paths();
            let rollout = wamn_platform_install::rollout::run(registry_auth_file, &ca_paths);
            interruptible(pin!(rollout), None).await
        }
    }
}

async fn deploy(args: &DeployArgs, registry_auth_file: Option<&Path>) -> anyhow::Result<()> {
    let values = args
        .values
        .canonicalize()
        .context("resolve the Helm values file")?;
    let infrastructure = matches!(args.only, None | Some(DeployChart::Infrastructure));
    let platform = matches!(args.only, None | Some(DeployChart::Platform));
    let registry_egress = platform.then(|| registry_egress(&values)).transpose()?;
    let ca_paths = crate::package_verbs::registry_ca_paths();
    let chart = bundle::select(&args.chart, registry_auth_file, &ca_paths, None).await?;
    let app_chart = app_chart_reference(&args.chart, chart.directory())?;
    let target = Target::developer("platform").await?;
    wamn_platform_install::install::install(
        &target,
        &chart.directory().join("platform"),
        &values,
        Releases {
            infrastructure,
            registry_egress,
        },
        &app_chart,
        args.system_database.map(|choice| match choice {
            DatabaseChoice::New => SystemDatabase::New,
            DatabaseChoice::Restore => SystemDatabase::Restore,
        }),
    )
    .await
}

pub(crate) async fn interruptible<T>(
    mut operation: Pin<&mut impl Future<Output = anyhow::Result<T>>>,
    shutdown: Option<tokio::sync::watch::Sender<bool>>,
) -> anyhow::Result<T> {
    let mut interrupt = signal(SignalKind::interrupt()).context("listen for interruption")?;
    let mut terminate = signal(SignalKind::terminate()).context("listen for termination")?;
    let hangup = shutdown
        .as_ref()
        .map(|_| signal(SignalKind::hangup()).context("listen for hangup"))
        .transpose()?;
    let hung_up = async {
        if let Some(mut signal) = hangup {
            signal.recv().await;
        } else {
            pending::<()>().await;
        }
    };

    let reason = tokio::select! {
        biased;
        _ = interrupt.recv() => "interrupted",
        _ = terminate.recv() => "terminated",
        () = hung_up => "disconnected",
        result = &mut operation => return result,
    };

    if let Some(shutdown) = shutdown {
        shutdown.send_replace(true);
        return operation.await;
    }
    // Dropping the platform operation stops its child processes and port forwards.
    anyhow::bail!("platform command {reason}")
}
