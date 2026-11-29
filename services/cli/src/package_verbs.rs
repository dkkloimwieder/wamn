//! Registry inputs for local artifact publication.

use anyhow::Context as _;
use clap::{Args, Parser};
use std::path::PathBuf;
use wamn_component_admission::ReleaseComponentAdmission;
use wamn_oci::package_artifact::OCI_CA_PATHS_ENV;
use wamn_oci::package_artifact::PackageRegistry;
use wamn_registry::{org_artifact_bases, registry_is_loopback};
use wamn_release::package_artifact::{ComponentPublisher, ComponentPush};
use wamn_release::release_package::RegistryPackagePublisher;

/// Registry access for package artifacts.
#[derive(Debug, Args)]
pub struct RegistryArgs {
    /// Explicit `<registry>/<repository>` base for package artifacts.
    #[arg(long)]
    pub artifact_base: String,

    /// `.dockerconfigjson` file carrying the registry credential.
    #[arg(long)]
    pub registry_auth_file: PathBuf,

    /// Use plain HTTP for exactly the registry in `--artifact-base`.
    #[arg(long, default_value_t = false)]
    pub insecure_registry: bool,

    #[command(flatten)]
    ca: RegistryCaArgs,
}

#[derive(Debug, Parser)]
struct RegistryCaArgs {
    /// PEM CA bundle trusted for the registry, on top of the compiled-in
    /// roots. Repeat or comma-delimit. Env `WASH_OCI_CA_PATHS`.
    #[arg(long = "oci-ca-path", env = OCI_CA_PATHS_ENV, value_delimiter = ',')]
    paths: Vec<PathBuf>,
}

impl RegistryCaArgs {
    fn from_env() -> Result<Self, clap::Error> {
        Self::try_parse_from(["wamn"])
    }
}

impl RegistryArgs {
    pub(crate) fn from_env(artifact_base: String) -> anyhow::Result<Self> {
        Ok(Self {
            insecure_registry: registry_is_loopback(&artifact_base),
            artifact_base,
            registry_auth_file: registry_auth_file().context("set WAMN_REGISTRY_AUTH_FILE")?,
            ca: RegistryCaArgs::from_env()?,
        })
    }

    pub(crate) fn registry(self) -> PackageRegistry {
        PackageRegistry {
            artifact_base: self.artifact_base,
            credentials: None,
            registry_auth_file: self.registry_auth_file,
            insecure_registry: self.insecure_registry,
            oci_ca_paths: self.ca.paths,
        }
    }
}

pub(crate) fn registry_ca_paths() -> anyhow::Result<Vec<PathBuf>> {
    Ok(RegistryCaArgs::from_env()?.paths)
}

pub(crate) fn registry_origin() -> anyhow::Result<String> {
    std::env::var("WAMN_REGISTRY").context("set WAMN_REGISTRY to the registry origin")
}

/// Read the operator's registry credential file path from the CLI environment.
pub fn registry_auth_file() -> Option<PathBuf> {
    std::env::var_os("WAMN_REGISTRY_AUTH_FILE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn package_registry() -> anyhow::Result<(PackageRegistry, String)> {
    let (artifact_base, component_artifact_base) = org_artifact_bases(&registry_origin()?);
    Ok((
        RegistryArgs::from_env(artifact_base)?.registry(),
        component_artifact_base,
    ))
}

pub(crate) fn package_publisher() -> RegistryPackagePublisher<'static> {
    RegistryPackagePublisher::new(&ReleaseComponentAdmission, &StockComponentPublisher)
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
