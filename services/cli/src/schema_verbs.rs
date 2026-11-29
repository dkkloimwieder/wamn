//! Product commands for schema inspection and SQL execution.

use std::{io::IsTerminal as _, path::PathBuf};

use anyhow::ensure;
use clap::{Args, Subcommand};
use serde_json::json;
use wamn_env::env::document::EnvFile;

use crate::operation_verbs::ControlHost;

#[derive(Debug, Subcommand)]
pub enum SchemaCommand {
    /// Compare published application SQL with the applied schema.
    Diff(SchemaArgs),
    /// Apply SQL for one published package digest without selecting code.
    #[command(
        long_about = "Apply pending SQL for the published package selected by --release. To clear a disposable project database, use schema reset."
    )]
    Apply(SchemaArgs),
    /// Discard data for every application in the selected disposable project database.
    #[command(
        long_about = "Stop users, drop migration-owned objects, clear application catalog state, runs, queued events and authored workflows, then reapply migrations. Platform schemas, credentials and CDC objects remain. The environment must be disposable."
    )]
    Reset(ResetArgs),
}

#[derive(Debug, Args)]
pub struct ResetArgs {
    /// The project whose database will be reset.
    #[arg(long)]
    pub project: wamn_registry::ProjectId,
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
    /// The project ID for the database reset.
    #[arg(long, value_name = "NAME")]
    confirm: Option<String>,
}

#[derive(Debug, Args)]
pub struct SchemaArgs {
    /// The declared application.
    pub app: wamn_registry::AppName,
    /// The target environment file.
    #[arg(long)]
    pub env: PathBuf,
    /// Select a published package digest. Diff defaults to the deployed package.
    #[arg(long)]
    pub release: Option<wamn_digest::Digest>,
}

pub async fn run(command: SchemaCommand) -> anyhow::Result<()> {
    let (args, apply) = match command {
        SchemaCommand::Reset(args) => {
            let document = EnvFile::compile(&args.env)?.into_project(&args.project)?;
            let answer = if let Some(confirm) = args.confirm {
                confirm
            } else {
                ensure!(
                    std::io::stdin().is_terminal(),
                    "schema reset requires a terminal confirmation"
                );
                eprintln!("Type project {} to reset its database:", args.project);
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                answer
            };
            ensure!(
                answer.trim() == args.project.as_str(),
                "project confirmation differs"
            );
            return ControlHost::from_env(None)?
                .project(
                    "schema.reset",
                    &document.settings.project,
                    &document.settings.env,
                    json!({}),
                )
                .await;
        }
        SchemaCommand::Diff(args) => (args, false),
        SchemaCommand::Apply(args) => (args, true),
    };
    let file = EnvFile::compile(&args.env)?;
    ensure!(
        !apply || args.release.is_some(),
        "schema apply requires --release"
    );
    let triple = file.triple(file.app_project(&args.app)?);
    let host = ControlHost::from_env(None)?;
    host.project(
        if apply { "schema.apply" } else { "schema.diff" },
        &triple.project,
        &triple.env,
        json!({"app":args.app,"release":args.release}),
    )
    .await
}
