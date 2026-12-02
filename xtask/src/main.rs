//! Repository task entry point.

use std::path::PathBuf;

use clap::Parser as _;
use wamn_oci::package_artifact::REGISTRY_AUTH_FILE_ENV;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = xtask::Args::parse();
    let registry_auth_file = std::env::var_os(REGISTRY_AUTH_FILE_ENV).map(PathBuf::from);
    xtask::run(args, registry_auth_file.as_deref()).await
}
