//! Command-line inputs and signals for watched product deployment.

use std::path::{Path, PathBuf};
use std::pin::pin;
use wamn_build::dev::{self, development};
use wamn_build::source_build::SourceBuilder;
use wamn_build::source_deploy::publish_development;
use wamn_build::watch::{FilesystemInvalidationSource, GitSource};
use wamn_env::env::document::{EnvDocument, EnvFile};
use wamn_registry::AppName;

use anyhow::Context as _;
use clap::Args;

use crate::build_verbs::RefreshDescribeArgs;
use crate::operation_verbs::ControlHost;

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
pub async fn run(args: DevCommandArgs) -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL").ok();
    let build = SourceBuilder {
        describe: args.describe.mode(database_url.as_deref(), false)?,
    };
    let (document, app) = read_development_env(&args.env)?;
    ControlHost::for_org_from_env(&document.settings.org)?
        .check_session()
        .await?;
    let first = development::prepare(&args.overlay_root).await?;
    let source = if args.watch {
        let git = GitSource::discover(&args.overlay_root).await?;
        let inputs = development::watch_inputs(&first, &args.env)?;
        let mut source =
            FilesystemInvalidationSource::new(inputs.roots, inputs.shared, git).await?;
        source.replace_configuration_files(inputs.files)?;
        Some(source)
    } else {
        None
    };
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let publisher = crate::package_verbs::package_publisher();
    let mut first = Some((document, app, first));
    let operation = pin!(dev::run(source, receiver, async |source| {
        let result = async {
            let (document, app, pass) = if let Some(first) = first.take() {
                first
            } else {
                let (document, app) = read_development_env(&args.env)?;
                let pass = development::prepare(&args.overlay_root).await?;
                if let Some(source) = source {
                    source
                        .replace_inputs(development::watch_inputs(&pass, &args.env)?)
                        .await?;
                }
                (document, app, pass)
            };
            let host = ControlHost::for_org_from_env(&document.settings.org)?;
            let release = publish_development(
                &build,
                &publisher,
                || crate::package_verbs::package_registry(&host),
                pass,
            )
            .await?;
            crate::app_verbs::deploy_release(&host, &document, &app, release).await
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

fn read_development_env(path: &Path) -> anyhow::Result<(EnvDocument, AppName)> {
    let file = EnvFile::compile(path)?;
    let app = file.only_app()?.clone();
    Ok((file.into_app(&app)?, app))
}

#[cfg(test)]
mod tests {
    use super::{EnvFile, read_development_env};

    #[test]
    fn development_selects_one_app_across_projects() -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let write_env = |first: &str, second: &str| {
            std::fs::write(
                file.path(),
                format!(
                    "\
org: acme
env: dev
target: local
revocation_seconds: 60
projects:
  - name: first
    database: {{instances: 1, storage: 1Gi, cpu: 1m, memory: 1Gi}}
    apps: {first}
  - name: second
    database: {{instances: 1, storage: 1Gi, cpu: 1m, memory: 1Gi}}
    apps: {second}
"
                ),
            )
        };

        write_env("{}", "{demo: {}}")?;
        let (document, app) = read_development_env(file.path())?;
        assert_eq!(app.as_str(), "demo");
        assert_eq!(document.settings.project.as_str(), "second");

        for (first, second) in [("{}", "{}"), ("{other: {}}", "{demo: {}}")] {
            write_env(first, second)?;
            let expected = EnvFile::compile(file.path())?.only_app().unwrap_err();
            let error = read_development_env(file.path()).unwrap_err();
            assert_eq!(error.to_string(), expected.to_string());
        }
        Ok(())
    }
}
