//! Registry inputs for local artifact publication.

use anyhow::Context as _;
use std::path::PathBuf;
use wamn_component_admission::EngineComponentAdmission;
use wamn_oci::package_artifact::{PackageRegistry, REGISTRY_CA_PATHS_ENV, parse_registry_ca_paths};
use wamn_registry::{org_artifact_bases, registry_is_loopback};
use wamn_release::package_artifact::{ComponentPublisher, ComponentPush};
use wamn_release::release_package::RegistryPackagePublisher;

pub(crate) fn registry_ca_paths() -> Vec<PathBuf> {
    parse_registry_ca_paths(std::env::var_os(REGISTRY_CA_PATHS_ENV).as_deref())
}

fn registry_origin() -> anyhow::Result<String> {
    std::env::var("WAMN_REGISTRY").context("set WAMN_REGISTRY to the registry origin")
}

/// Read the operator's registry credential file path from the CLI environment.
pub fn registry_auth_file() -> Option<PathBuf> {
    std::env::var_os("WAMN_REGISTRY_AUTH_FILE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn artifact_registry(
    artifact_base: impl FnOnce(&str) -> String,
) -> anyhow::Result<PackageRegistry> {
    registry_for_base(artifact_base(&registry_origin()?))
}

pub(crate) fn package_registry() -> anyhow::Result<(PackageRegistry, String)> {
    let (artifact_base, component_artifact_base) = org_artifact_bases(&registry_origin()?);
    Ok((registry_for_base(artifact_base)?, component_artifact_base))
}

fn registry_for_base(artifact_base: String) -> anyhow::Result<PackageRegistry> {
    Ok(PackageRegistry {
        insecure_registry: registry_is_loopback(&artifact_base),
        artifact_base,
        credentials: None,
        registry_auth_file: registry_auth_file().context("set WAMN_REGISTRY_AUTH_FILE")?,
        oci_ca_paths: registry_ca_paths(),
    })
}

pub(crate) fn package_publisher() -> RegistryPackagePublisher<'static> {
    RegistryPackagePublisher::new(&EngineComponentAdmission, &StockComponentPublisher)
}

/// Inputs for publication of existing source build output.
#[derive(Debug, clap::Args)]
pub struct PublishArgs {
    /// Build directory of a package with built dependencies.
    package: PathBuf,
}

/// Publish existing build output and print the top package OCI digest.
pub async fn publish(args: PublishArgs) -> anyhow::Result<()> {
    let (registry, component_base) = package_registry()?;
    let digest = wamn_build::source_deploy::publish_built_from_env(
        &package_publisher(),
        &registry,
        &component_base,
        &args.package,
    )
    .await?;
    println!("{digest}");
    Ok(())
}

struct StockComponentPublisher;

#[async_trait::async_trait]
impl ComponentPublisher for StockComponentPublisher {
    async fn push(&self, request: ComponentPush<'_>) -> anyhow::Result<wamn_digest::Digest> {
        wash_runtime::oci::set_extra_ca_certificates(request.ca_paths)?;
        let digest = wash_runtime::oci::push_component(
            request.reference,
            request.component.bytes(),
            wash_runtime::oci::OciConfig {
                credentials: request
                    .credentials
                    .map(|(user, password)| (user.to_owned(), password.to_owned())),
                insecure: request.insecure,
                ..Default::default()
            },
            None,
        )
        .await?;
        Ok(digest.parse()?)
    }
}
