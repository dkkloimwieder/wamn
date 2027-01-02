//! Registry inputs for local artifact publication.

use crate::operation_verbs::ControlHost;
use anyhow::Context as _;
use std::path::PathBuf;
use std::sync::Arc;
use wamn_component_admission::EngineComponentAdmission;
use wamn_oci::package_artifact::{
    PackageRegistry, REGISTRY_AUTH_FILE_ENV, REGISTRY_CA_PATHS_ENV, RegistryAuthSource,
    parse_registry_ca_paths, registry_credentials::RegistryCredentials,
};
use wamn_registry::{org_artifact_bases, registry_is_loopback};
use wamn_release::package_artifact::{ComponentPublisher, ComponentPush};
use wamn_release::release_package::RegistryPackagePublisher;
use wamn_routes::HostOperation;
use wash_runtime::cache::{CredentialKey, OciCache, RegistryAuth};

/// Read the CA bundle paths for registry connections from the environment.
pub fn registry_ca_paths() -> Vec<PathBuf> {
    parse_registry_ca_paths(std::env::var_os(REGISTRY_CA_PATHS_ENV).as_deref())
}

fn registry_origin() -> anyhow::Result<String> {
    std::env::var("WAMN_REGISTRY").context("set WAMN_REGISTRY to the registry origin")
}

pub fn registry_auth_file() -> Option<PathBuf> {
    std::env::var_os(REGISTRY_AUTH_FILE_ENV)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn artifact_registry(
    registry_auth_file: Option<PathBuf>,
    artifact_base: impl FnOnce(&str) -> String,
) -> anyhow::Result<PackageRegistry> {
    let base = artifact_base(&registry_origin()?);
    let file = registry_auth_file.with_context(|| format!("set {REGISTRY_AUTH_FILE_ENV}"))?;
    Ok(registry_for_base(base, RegistryAuthSource::File(file)))
}

pub(crate) async fn package_registry(
    host: &ControlHost,
) -> anyhow::Result<(PackageRegistry, String)> {
    let value = host
        .call(
            HostOperation::RegistryTokenIssue.name(),
            &serde_json::json!({}),
        )
        .await?;
    let answer: wamn_routes::host_wire::RegistryTokenIssueResult = serde_json::from_value(value)
        .map_err(|_| anyhow::anyhow!("invalid registry access response"))?;
    let auth = match (answer.username, answer.password, answer.expires_at) {
        (Some(user), Some(password), Some(_)) => {
            RegistryAuthSource::Supplied(RegistryCredentials::new(user, password))
        }
        (None, None, None) => RegistryAuthSource::Anonymous,
        _ => anyhow::bail!("incomplete registry credentials"),
    };
    let (base, components) = org_artifact_bases(&answer.registry);
    Ok((registry_for_base(base, auth), components))
}

fn registry_for_base(artifact_base: String, auth: RegistryAuthSource) -> PackageRegistry {
    PackageRegistry {
        insecure_registry: registry_is_loopback(&artifact_base),
        artifact_base,
        auth,
        oci_ca_paths: registry_ca_paths(),
    }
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
    let host = ControlHost::from_env(None)?;
    let digest = wamn_build::source_deploy::publish_built_from_env(
        &package_publisher(),
        || package_registry(&host),
        &args.package,
    )
    .await?;
    println!("{digest}");
    Ok(())
}

struct StockComponentPublisher;

// Without explicit credentials, wash would look up the user's Docker login.
#[async_trait::async_trait]
impl OciCache for StockComponentPublisher {
    async fn oci_get_credentials(&self, _: &CredentialKey) -> anyhow::Result<Option<RegistryAuth>> {
        Ok(Some(RegistryAuth::Anonymous))
    }
}

#[async_trait::async_trait]
impl ComponentPublisher for StockComponentPublisher {
    async fn push(&self, request: ComponentPush<'_>) -> anyhow::Result<wamn_digest::Digest> {
        wash_runtime::oci::set_extra_ca_certificates(request.ca_paths)?;
        let digest = wash_runtime::oci::push_component(
            request.reference,
            request.component.bytes(),
            wash_runtime::oci::OciConfig {
                cache: Some(Arc::new(StockComponentPublisher)),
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
