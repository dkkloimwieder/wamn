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
use wamn_registry::{ProjectId, Triple};

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Provision an environment with the platform admin kubeconfig.
    Create {
        /// The environment file.
        #[arg(long)]
        env: PathBuf,
    },
    Apply(Apply),
    Activate(EnvTarget),
    Deactivate(EnvTarget),
    DeactivateProject(DeactivateProject),
    /// Restore a project database from its archive.
    Restore {
        #[arg(value_name = "ORG/ENV")]
        environment: String,
        #[arg(long)]
        project: ProjectId,
        /// RFC 3339 time with an offset. Omit to restore to the end of the archive.
        #[arg(long, value_name = "TIME")]
        to: Option<String>,
        /// Repeat the project name to replace a live database.
        #[arg(long, value_name = "PROJECT")]
        confirm: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct EnvTarget {
    #[arg(value_name = "ORG/ENV/PROJECT", value_parser = parse_coordinate)]
    coordinate: Triple,
}

#[derive(Debug, Subcommand)]
pub enum ProjectCommand {
    Activate { project: ProjectId },
    Deactivate { project: ProjectId },
}

impl ProjectCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        let (operation, project) = match self {
            Self::Activate { project } => ("project.activate", project),
            Self::Deactivate { project } => ("project.deactivate", project),
        };
        ControlHost::from_env(None)?
            .change_status(operation, &project, None)
            .await
    }
}

#[derive(Debug, Args)]
pub struct Apply {
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
    #[arg(long)]
    pub app: Option<wamn_registry::AppName>,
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
    let result = ControlHost::for_org_from_env(&target.org)?
        .call(
            "pat.revoke",
            &json!({"project":target.project,"env":target.env,"token_prefix":args.prefix}),
        )
        .await?;
    println!("{result}");
    Ok(())
}

pub async fn run(command: Command, registry_auth_file: Option<&Path>) -> anyhow::Result<()> {
    let (operation, triple, value) = match command {
        Command::Create { env } => {
            let document = EnvFile::decode(&env)?;
            return wamn_platform_install::env_install::create(
                &document.org,
                &document.env,
                document.prod,
                registry_auth_file,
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
                json!({"document":document,"app":args.app}),
            )
        }
        Command::Activate(ref target) | Command::Deactivate(ref target) => {
            let operation = if matches!(command, Command::Activate(_)) {
                "env.activate"
            } else {
                "env.deactivate"
            };
            let triple = &target.coordinate;
            return ControlHost::for_org_from_env(&triple.org)?
                .change_status(operation, &triple.project, Some(&triple.env))
                .await;
        }
        Command::Restore {
            environment,
            project,
            to,
            confirm,
        } => {
            let triple = parse_coordinate(&format!("{environment}/{project}"))?;
            return ControlHost::for_org_from_env(&triple.org)?
                .env(
                    "project_env.restore",
                    &triple,
                    json!({"to":to,"confirm":confirm}),
                )
                .await
                .context("restore project database");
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
