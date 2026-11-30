//! Command-line inputs and signals for watched product deployment.

use std::path::PathBuf;
use std::pin::pin;
use wamn_build::dev::{self, development};
use wamn_build::source_build::SourceBuilder;
use wamn_build::source_deploy::publish_development;
use wamn_build::watch::{FilesystemInvalidationSource, GitSource};

use anyhow::{Context as _, bail};
use clap::Args;

use crate::build_verbs::RefreshDescribeArgs;

/// Inputs for development against an installed platform.
#[derive(Debug, Args)]
pub struct DevCommandArgs {
    /// Authored environment document on the development cluster.
    #[arg(long, value_name = "FILE")]
    env: PathBuf,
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
pub async fn run(args: DevCommandArgs, registry_auth_file: Option<PathBuf>) -> anyhow::Result<()> {
    crate::operation_verbs::ControlHost::from_env(None)?;
    let database_url = std::env::var("DATABASE_URL");
    if args.describe.refresh_describe && matches!(database_url, Err(std::env::VarError::NotPresent))
    {
        bail!("set DATABASE_URL");
    }
    let build = SourceBuilder {
        describe: args.describe.mode(database_url.as_deref().ok(), false),
    };
    let first = development::prepare(&args.env, &args.overlay_root).await?;
    let source = if args.watch {
        let git = GitSource::discover(&args.overlay_root).await?;
        let inputs = development::watch_inputs(&first.1, &args.env)?;
        let mut source =
            FilesystemInvalidationSource::new(inputs.roots, inputs.shared, git).await?;
        source.replace_configuration_files(inputs.files)?;
        Some(source)
    } else {
        None
    };
    let (registry, component_base) = crate::package_verbs::package_registry(registry_auth_file)?;
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let publisher = crate::package_verbs::package_publisher();
    let mut first = Some(first);
    let operation = pin!(dev::run(source, receiver, async |source| {
        let result = async {
            let (app, sources) = if let Some(pass) = first.take() {
                pass
            } else {
                let pass = development::prepare(&args.env, &args.overlay_root).await?;
                if let Some(source) = source {
                    source
                        .replace_inputs(development::watch_inputs(&pass.1, &args.env)?)
                        .await?;
                }
                pass
            };
            let (app, release) =
                publish_development(&build, &publisher, &registry, &component_base, app, sources)
                    .await?;
            crate::app_verbs::deploy(
                crate::app_verbs::DeployArgs {
                    package: None,
                    release: Some(release),
                    app,
                    env: args.env.clone(),
                    describe: RefreshDescribeArgs::default(),
                },
                None,
            )
            .await
        }
        .await;
        if args.watch
            && let Err(error) = &result
        {
            eprintln!("{error:#}");
        }
        result
    }));
    crate::platform_verbs::interruptible(operation, Some(shutdown))
        .await
        .context("run development deployment")
}
