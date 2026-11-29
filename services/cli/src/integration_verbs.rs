//! Integration builds and publication.

use std::path::PathBuf;

use wamn_registry::integration_artifact_base;

use crate::package_verbs::{RegistryArgs, registry_origin};

/// Build and publish a WebAssembly integration.
#[derive(Debug, clap::Args)]
pub struct IntegrationArgs {
    #[command(subcommand)]
    command: IntegrationCommand,
}

#[derive(Debug, clap::Subcommand)]
enum IntegrationCommand {
    /// Build and push an integration to the platform registry.
    Build {
        code: wamn_registry::integration_code::IntegrationCode,
        /// Repository that contains apps/guests/<code> or integrations/<code>.
        #[arg(long, default_value = ".")]
        repository: PathBuf,
    },
}

/// Build and push the integration, then print its manifest digest.
pub async fn run(args: IntegrationArgs) -> anyhow::Result<()> {
    let IntegrationCommand::Build { code, repository } = args.command;
    let registry =
        RegistryArgs::from_env(integration_artifact_base(&registry_origin()?))?.registry();
    let digest = wamn_build::integration::build(&repository, &code, &registry).await?;
    println!("{digest}");
    Ok(())
}
