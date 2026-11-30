//! Install an org and invite its first owner.

use std::{net::IpAddr, num::NonZeroU16, path::Path};

use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wamn_registry::{OrgId, name};

use crate::provision_org::OAUTH_ENCRYPTION_INPUT;
use crate::release_chart::{PodRegistry, pod_registry_reference};
use crate::{org_install::OrgInstaller, platform_registry::docker_configuration};
use wamn_postgres::database::ConnectionConfig;

pub use crate::platform_registry::registry_configuration;

/// The ConfigMap with the public system database CA in each org and env namespace.
pub const SYSTEM_DATABASE_CA: &str = "wamn-pg-ca";

/// Network settings shared by the platform, environment, and application charts.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkloadNetwork {
    pub host_http_port: NonZeroU16,
    pub excluded_ipv4_ranges: Vec<String>,
}

/// The cluster provider named by the platform chart.
#[derive(Debug, Copy, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Kind,
    Gcp,
}

impl Provider {
    /// Read the provider from the platform's public inputs.
    pub fn from_inputs(inputs: &Value) -> anyhow::Result<Self> {
        Self::deserialize(&inputs["provider"]).context("read provider from wamn-org-inputs")
    }

    /// Read the registry address for pods on kind if the chart supplies one.
    pub fn pod_registry(self, inputs: &Value) -> anyhow::Result<Option<PodRegistry>> {
        match self {
            Self::Kind if inputs.get("podRegistry").is_some() => {
                let registry = field(inputs, "registry")?;
                let publishing = registry.split('/').next().unwrap_or(registry).to_owned();
                let address = field(inputs, "podRegistry")?.to_owned();
                Ok(Some(PodRegistry {
                    publishing,
                    address,
                }))
            }
            Self::Kind | Self::Gcp => Ok(None),
        }
    }
}

/// Public platform inputs for org and env provisioning.
#[derive(Debug)]
pub struct OrgInputs {
    pub values: Value,
    pub database: ConnectionConfig,
    pub api_server: Vec<Value>,
}

/// Install the org release, provision its logins, wait for kind TLS, then invite its owner.
pub async fn create(
    org: &OrgId,
    owner: &str,
    installation: &OrgInstaller,
    registry_auth_file: Option<&Path>,
) -> anyhow::Result<()> {
    wamn_principal::require_email(owner)?;
    let OrgInputs {
        values: inputs,
        database,
        api_server,
    } = installation.inputs().await?;
    let inputs = &inputs["data"];
    let image = control_image(inputs)?;
    let provider = Provider::from_inputs(inputs)?;
    let values = org_values(inputs, provider, &database, org, &api_server)?;
    let credentials = if provider == Provider::Kind {
        Some(docker_configuration(
            registry_auth_file,
            field(inputs, "registry")?,
            field(&values, "registry")?,
        )?)
    } else {
        None
    };
    installation.install_release(org, &values).await?;
    if let Some(credentials) = credentials {
        installation
            .write_registry_credentials(org, &credentials)
            .await?;
    }
    let job_uid = installation.provision_logins(org, image, &database).await?;
    installation.wait_for_trust(org).await?;
    installation.reload_control(org, &job_uid).await?;
    if provider == Provider::Kind {
        installation.wait_for_public_certificate(org).await?;
    }
    installation.invite_owner(org, image, owner).await
}

pub(crate) fn control_image(inputs: &Value) -> anyhow::Result<&str> {
    let image = field(inputs, "controlImage")?;
    let (_, digest) = image.rsplit_once('@').context(
        "pin systemSql.image in the platform release so org control and its Jobs use an immutable image",
    )?;
    digest.parse::<wamn_digest::Digest>()?;
    Ok(image)
}

/// The org chart values from the platform's public org inputs.
pub fn org_values(
    inputs: &Value,
    provider: Provider,
    database: &ConnectionConfig,
    org: &OrgId,
    api_server: &[Value],
) -> anyhow::Result<Value> {
    let image = field(inputs, "controlImage")?;
    let app_chart = field(inputs, "appChart")?;
    let (_, digest) = app_chart
        .strip_prefix("oci://")
        .and_then(|reference| reference.rsplit_once('@'))
        .filter(|(repository, _)| !repository.is_empty())
        .context("pin appChart in the platform release to an OCI chart digest")?;
    digest
        .parse::<wamn_digest::Digest>()
        .context("invalid appChart digest in the platform release")?;
    let registry = field(inputs, "registry")?;
    let pod_registry = provider.pod_registry(inputs)?;
    let registry_egress = registry_destinations(inputs)?;
    let workload_network: WorkloadNetwork = serde_json::from_str(field(inputs, "workloadNetwork")?)
        .context("decode workloadNetwork from wamn-org-inputs")?;
    let oauth_encryption: Value = serde_json::from_str(field(inputs, OAUTH_ENCRYPTION_INPUT)?)
        .context("decode the platform OAuth encryption configuration")?;
    let mut network_policy = json!({"apiServer": api_server, "registry": registry_egress});
    if oauth_encryption["provider"] == "gcp" {
        network_policy["gcpEncryption"] = json!([
            // GKE Workload Identity endpoints for standard and Dataplane V2 clusters.
            {"cidr": "169.254.169.252/32", "port": 988},
            {"cidr": "169.254.169.254/32", "port": 80},
            // The restricted Google API addresses that serve Cloud KMS.
            {"cidr": "199.36.153.4/30", "port": 443}
        ]);
    }
    let internal_registry = pod_registry_reference(registry, pod_registry.as_ref());
    Ok(json!({
        "org": org, "base": field(inputs, "base")?, "registry": internal_registry,
        "provider": provider,
        "controlName": name::control_resource(org),
        "controlAccount": name::control_service_account(org),
        "networkPolicy": network_policy,
        "control": {
            "image": image,
            "configuration": {
                "org": org,
                "database": {
                    "host": field(inputs, "controlDatabaseHost")?,
                    "port": database.port,
                    "database": database.database,
                    "credentials": {"namespace": org},
                    "server_ca": {"namespace": org, "name": SYSTEM_DATABASE_CA},
                },
                "identity_issuer": field(inputs, "identityIssuer")?,
                "nats_url": field(inputs, "natsUrl")?,
                "registry": internal_registry,
                "platform_registry": internal_registry,
                "worker_image": image,
                "chart": app_chart,
                "pod_registry": pod_registry,
                "registry_token_metadata": provider == Provider::Gcp,
                "workload_network": workload_network,
                "oauth_encryption": oauth_encryption,
            },
        },
    }))
}

pub(crate) fn registry_destinations(inputs: &Value) -> anyhow::Result<Vec<Value>> {
    let registry_egress: Vec<Value> = serde_json::from_str(field(inputs, "registryEgress")?)
        .context("decode registryEgress from wamn-org-inputs")?;
    ensure!(
        !registry_egress.is_empty(),
        "registryEgress in wamn-org-inputs must be a nonempty list"
    );
    for (index, destination) in registry_egress.iter().enumerate() {
        let valid_shape = destination
            .as_object()
            .is_some_and(|fields| fields.len() == 2);
        let cidr = destination["cidr"]
            .as_str()
            .and_then(|cidr| cidr.split_once('/'));
        let valid_cidr = cidr.is_some_and(|(address, prefix)| {
            let (Ok(address), Ok(bits)) = (address.parse::<IpAddr>(), prefix.parse::<u8>()) else {
                return false;
            };
            prefix.bytes().all(|byte| byte.is_ascii_digit())
                && bits <= if address.is_ipv4() { 32 } else { 128 }
        });
        let valid_port = destination["port"]
            .as_u64()
            .is_some_and(|port| (1..=u64::from(u16::MAX)).contains(&port));
        ensure!(
            valid_shape && valid_cidr && valid_port,
            "registryEgress entry {index} in wamn-org-inputs must contain a valid CIDR and TCP port"
        );
    }
    Ok(registry_egress)
}

/// Read a required string from the platform inputs.
pub fn field<'a>(object: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    object[key]
        .as_str()
        .filter(|value| !value.is_empty())
        .with_context(|| format!("platform configuration has no {key}"))
}
