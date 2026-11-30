//! Product commands for canonical application release selections.

use anyhow::Context as _;
use clap::Args;
use serde_json::json;
use std::path::PathBuf;
use wamn_build::source_build::SourceBuilder;
use wamn_env::env::{
    self,
    document::{EnvDocument, EnvFile},
};
use wamn_registry::AppName;

use crate::build_verbs::RefreshDescribeArgs;
use crate::operation_verbs::ControlHost;

#[derive(Debug, Args)]
pub struct DeployArgs {
    /// The selected application's source package directory.
    #[arg(required_unless_present = "release", conflicts_with = "release")]
    pub package: Option<PathBuf>,
    /// The published application release digest.
    #[arg(long)]
    pub release: Option<wamn_digest::Digest>,
    /// The application to deploy.
    #[arg(long)]
    pub app: wamn_registry::AppName,
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
    #[command(flatten)]
    pub(crate) describe: RefreshDescribeArgs,
}

#[derive(Debug, Args)]
pub struct RollbackArgs {
    pub app: wamn_registry::AppName,
    /// Restore the content of this Helm revision.
    #[arg(long)]
    pub revision: Option<std::num::NonZeroU32>,
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Restrict status to this application's project.
    pub app: Option<wamn_registry::AppName>,
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
}

pub async fn deploy(args: DeployArgs, registry_auth_file: Option<PathBuf>) -> anyhow::Result<()> {
    anyhow::ensure!(
        args.package.is_some() || !args.describe.refresh_describe,
        "--refresh-describe requires a source package"
    );
    let host = ControlHost::from_env(None)?;
    let document = EnvFile::compile(&args.env)?.into_app(&args.app)?;
    let digest = match args.package {
        Some(package) => {
            let selected = env::analyse::select_app(&document, Some(&args.app))?;
            let database_url = std::env::var("DATABASE_URL").ok();
            let describe = args.describe.mode(database_url.as_deref(), false)?;
            let (registry, component_base) =
                crate::package_verbs::package_registry(registry_auth_file)?;
            let published = wamn_build::source_deploy::publish_from_env(
                &SourceBuilder {
                    describe: Ok(describe),
                },
                &crate::package_verbs::package_publisher(),
                &registry,
                &component_base,
                &selected,
                &package,
            )
            .await?;
            published.1
        }
        None => args
            .release
            .context("select a source package or --release")?,
    };
    deploy_release(&host, &document, &args.app, digest).await
}

pub(crate) async fn deploy_release(
    host: &ControlHost,
    document: &EnvDocument,
    app: &AppName,
    release: wamn_digest::Digest,
) -> anyhow::Result<()> {
    host.project(
        "app.deploy",
        &document.settings.project,
        &document.settings.env,
        json!({"release":release,"app":app}),
    )
    .await
}

pub async fn rollback(args: RollbackArgs) -> anyhow::Result<()> {
    let document = EnvFile::compile(&args.env)?;
    let triple = document.triple(document.app_project(&args.app)?);
    ControlHost::from_env(None)?
        .project(
            "app.rollback",
            &triple.project,
            &triple.env,
            json!({"app":args.app,"revision":args.revision}),
        )
        .await
}

pub async fn status(args: StatusArgs) -> anyhow::Result<()> {
    let document = EnvFile::compile(&args.env)?;
    let projects: Vec<_> = match args.app {
        Some(app) => vec![document.app_project(&app)?],
        None => document
            .projects
            .iter()
            .map(|project| &project.name)
            .collect(),
    };
    let host = ControlHost::from_env(None)?;
    let mut statuses = Vec::with_capacity(projects.len());
    let mut failed = false;
    for project in projects {
        let selection = json!({"project":project,"env":document.env});
        match host.call("env.status", &selection).await {
            Ok(status) => statuses.push(json!({"project":project,"status":status})),
            Err(error) => {
                failed = true;
                statuses.push(json!({"project":project,"error":format!("{error:#}")}));
            }
        }
    }
    println!("{}", serde_json::to_string_pretty(&statuses)?);
    anyhow::ensure!(!failed, "could not read status for every selected project");
    Ok(())
}
