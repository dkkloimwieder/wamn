//! Integration builds and publication.

use std::path::PathBuf;

use anyhow::Context as _;
use wamn_oci::package_artifact::PackageRegistry;
use wamn_registry::{integration_artifact_base, registry_is_loopback};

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
    let origin =
        std::env::var("WAMN_REGISTRY").context("set WAMN_REGISTRY to the platform registry")?;
    let registry = PackageRegistry {
        artifact_base: integration_artifact_base(&origin),
        credentials: None,
        registry_auth_file: std::env::var_os("WAMN_REGISTRY_AUTH_FILE")
            .context("set WAMN_REGISTRY_AUTH_FILE to the platform registry credential file")?
            .into(),
        insecure_registry: registry_is_loopback(&origin),
        oci_ca_paths: std::env::var_os("WAMN_OCI_CA_PATHS")
            .iter()
            .flat_map(std::env::split_paths)
            .filter(|path| !path.as_os_str().is_empty())
            .collect(),
    };
    let digest = wamn_build::integration::build(&repository, &code, &registry).await?;
    println!("{digest}");
    Ok(())
}
