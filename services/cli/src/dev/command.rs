//! Command-line inputs and signals for watched product deployment.

use std::path::PathBuf;
use wamn_build::dev::{self, development};
use wamn_build::source_build::SourceBuilder;
use wamn_build::source_deploy::publish_development;
use wamn_build::watch::{FilesystemInvalidationSource, GitSource};

use anyhow::Context as _;
use clap::Args;
use tokio::signal::unix::{SignalKind, signal};

use crate::build_verbs::RefreshDescribeArgs;

/// Inputs for development against an installed platform.
#[derive(Debug, Args)]
pub struct DevCommandArgs {
    /// Authored environment document on the development cluster.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
    /// Source package for the selected application.
    #[arg(long, value_name = "DIRECTORY")]
    overlay_root: PathBuf,
    /// Rebuild, publish and deploy when source inputs change.
    #[arg(long)]
    watch: bool,
    #[command(flatten)]
    describe: RefreshDescribeArgs,
}

/// Run the same source deployment as `wamn deploy` on each watch pass.
/// A deployed release stays available after this command exits.
pub async fn run(args: DevCommandArgs) -> anyhow::Result<()> {
    crate::operation_verbs::ControlHost::from_env()?;
    let build = SourceBuilder {
        describe: args.describe.mode(false),
    };
    let first = development::prepare(&args.config, &args.overlay_root).await?;
    let source = if args.watch {
        let git = GitSource::discover(&args.overlay_root).await?;
        let inputs = development::watch_inputs(&first.1, &args.config)?;
        let mut source =
            FilesystemInvalidationSource::new(inputs.roots, inputs.shared, git).await?;
        source.replace_configuration_files(inputs.files)?;
        Some(source)
    } else {
        None
    };
    let (registry, component_base) = crate::package_verbs::package_registry()?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let signals = tokio::spawn(async move {
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
            _ = hangup.recv() => {},
        }
        shutdown.send_replace(true);
    });
    let publisher = crate::package_verbs::package_publisher();
    let mut first = Some(first);
    let result = dev::run(source, receiver, async |source| {
        let result = async {
            let (app, sources) = if let Some(pass) = first.take() {
                pass
            } else {
                let pass = development::prepare(&args.config, &args.overlay_root).await?;
                if let Some(source) = source {
                    source
                        .replace_inputs(development::watch_inputs(&pass.1, &args.config)?)
                        .await?;
                }
                pass
            };
            let (app, release) =
                publish_development(&build, &publisher, &registry, &component_base, app, sources)
                    .await?;
            crate::app_verbs::deploy(crate::app_verbs::DeployArgs {
                package: None,
                release: Some(release),
                app,
                env: args.config.clone(),
                describe: RefreshDescribeArgs::default(),
            })
            .await
        }
        .await;
        if args.watch
            && let Err(error) = &result
        {
            eprintln!("{error:#}");
        }
        result
    })
    .await
    .context("run development deployment");
    signals.abort();
    result
}

/// Inputs for publication of existing source build output.
#[derive(Debug, Args)]
pub struct PublishArgs {
    /// Build directory of a package with built dependencies.
    package: PathBuf,
}

/// Publish existing build output and print the top package OCI digest.
pub async fn publish(args: PublishArgs) -> anyhow::Result<()> {
    let (registry, component_base) = crate::package_verbs::package_registry()?;
    let digest = wamn_build::source_deploy::publish_built_from_env(
        &crate::package_verbs::package_publisher(),
        &registry,
        &component_base,
        &args.package,
    )
    .await?;
    println!("{digest}");
    Ok(())
}
