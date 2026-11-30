//! Environment lifecycle clients. Control owns all deployed inputs.
use crate::operation_verbs::{ControlHost, parse_coordinate};
use anyhow::{Context as _, ensure};
use clap::{Args, Subcommand};
use serde_json::json;
use std::{
    io::IsTerminal as _,
    path::{Path, PathBuf},
};
use wamn_env::env::document::EnvFile;
use wamn_registry::{EnvName, OrgId, ProjectId, Triple};

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Provision an env using the admin kubeconfig for a kind platform.
    Create {
        #[arg(value_name = "ORG/ENV", value_parser = parse_env)]
        coordinate: EnvCoordinate,
        /// Mark this env as prod on first provisioning.
        #[arg(long)]
        prod: bool,
    },
    Apply(Apply),
    DeactivateProject(DeactivateProject),
}
/// An operator env coordinate without a project.
#[derive(Clone, Debug)]
pub struct EnvCoordinate {
    org: OrgId,
    env: EnvName,
}

fn parse_env(coordinate: &str) -> anyhow::Result<EnvCoordinate> {
    let (org, env) = coordinate.split_once('/').context("expected org/env")?;
    Ok(EnvCoordinate {
        org: org.parse()?,
        env: env.parse()?,
    })
}

#[derive(Debug, Args)]
pub struct Apply {
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
    #[arg(long)]
    pub app: Option<wamn_registry::AppName>,
    #[arg(long)]
    pub disposable: bool,
}
#[derive(Debug, Args)]
pub struct DeactivateProject {
    #[arg(value_name = "ORG/ENV/PROJECT", value_parser = parse_coordinate)]
    pub coordinate: wamn_registry::Triple,
    #[arg(long)]
    pub data: bool,
    /// The full org/env/project coordinate for data deletion.
    #[arg(long, value_name = "NAME", requires = "data")]
    confirm: Option<String>,
}
#[derive(Debug, Args)]
pub struct RevokePat {
    #[arg(long)]
    pub project: wamn_registry::ProjectId,
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
    #[arg(long)]
    pub prefix: wamn_identity_protocol::pat_prefix::PatPrefix,
}

pub(crate) fn project_coordinate(file: &Path, project: ProjectId) -> anyhow::Result<Triple> {
    let EnvFile { org, env, .. } = EnvFile::compile(file)?;
    wamn_registry::name::validate_project_env(&org, &project, &env)?;
    Ok(Triple::new(org, env, project))
}

pub async fn revoke_pat(args: RevokePat) -> anyhow::Result<()> {
    let target = project_coordinate(&args.env, args.project)?;
    let result = ControlHost::for_org_from_env(None, &target.org)?
        .call(
            "pat.revoke",
            &json!({"project":target.project,"env":target.env,"token_prefix":args.prefix}),
        )
        .await?;
    println!("{result}");
    Ok(())
}

pub async fn run(command: Command) -> anyhow::Result<()> {
    let (operation, triple, value) = match command {
        Command::Create { coordinate, prod } => {
            return wamn_platform_install::env_install::create(
                &coordinate.org,
                &coordinate.env,
                prod,
                crate::package_verbs::registry_auth_file().as_deref(),
                &crate::package_verbs::registry_ca_paths(),
            )
            .await;
        }
        Command::Apply(args) => {
            let document = EnvFile::compile(&args.env)?;
            let project = match &args.app {
                Some(app) => document.app_project(app)?,
                None => &document.projects[0].name,
            };
            let triple = document.triple(project);
            (
                "env.configure",
                triple,
                json!({"document":document,"disposable":args.disposable.then_some(true),"app":args.app}),
            )
        }
        Command::DeactivateProject(args) => {
            if args.data {
                let coordinate = args.coordinate.to_string();
                let answer = if let Some(confirm) = args.confirm {
                    confirm
                } else {
                    ensure!(
                        std::io::stdin().is_terminal(),
                        "data deletion requires a terminal confirmation"
                    );
                    eprintln!("Type {coordinate} to delete its data:");
                    let mut answer = String::new();
                    std::io::stdin().read_line(&mut answer)?;
                    answer
                };
                ensure!(
                    answer.trim() == coordinate,
                    "environment confirmation differs"
                );
            }
            (
                "project_env.deactivate",
                args.coordinate,
                json!({"data":args.data}),
            )
        }
    };
    ControlHost::from_env(None)?
        .env(operation, &triple, value)
        .await
        .context("environment lifecycle")
}
