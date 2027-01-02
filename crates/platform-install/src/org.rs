//! Install an org and invite its first owner.

use std::{
    net::IpAddr,
    num::{NonZeroU16, NonZeroU32},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wamn_kubernetes::Target;
use wamn_registry::{OrgId, name};

use crate::env_install::select_bundle;
use crate::org_install::{OrgInstaller, PLATFORM, provisioning_inputs};
use crate::provision_org::{CONTROL_SECRET, OAUTH_ENCRYPTION_INPUT, SQL_ACCOUNT};
use crate::release_chart::{PodRegistry, oci_chart_digest, pod_registry_reference};
use wamn_postgres::database::ConnectionConfig;

/// The ConfigMap with the public system database CA in each org and env namespace.
pub const SYSTEM_DATABASE_CA: &str = "wamn-pg-ca";

/// Network settings shared by the platform, environment, and application charts.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkloadNetwork {
    pub host_http_port: NonZeroU16,
    pub excluded_ipv4_ranges: Vec<String>,
}

/// The collector endpoint and sampler settings for hosts and operation Jobs.
#[derive(Debug)]
pub struct TraceSettings {
    pub endpoint: String,
    pub sampler: String,
    pub sampling_ratio: String,
}

/// Read trace settings from the platform's public org inputs.
pub fn trace_settings(inputs: &Value) -> anyhow::Result<TraceSettings> {
    Ok(TraceSettings {
        endpoint: field(inputs, "traceEndpoint")?.into(),
        sampler: field(inputs, "traceSampler")?.into(),
        sampling_ratio: field(inputs, "traceSamplingRatio")?.into(),
    })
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

    pub(crate) fn registry_token_metadata(self) -> bool {
        self == Self::Gcp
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

/// Install the org from the pinned platform bundle and invite its owner.
///
/// # Errors
/// Returns an error if the email is invalid or any install or invitation step fails.
pub async fn create(
    org: &OrgId,
    owner: &str,
    registry_auth_file: Option<&Path>,
    registry_ca_paths: &[PathBuf],
) -> anyhow::Result<()> {
    wamn_principal::require_email(owner)?;
    let target = Target::developer(PLATFORM).await?;
    let inputs = provisioning_inputs(&target).await?;
    let bundle = select_bundle(&inputs, registry_auth_file, registry_ca_paths).await?;
    let installation = OrgInstaller::from_bundle(target, &bundle);
    install(org, &installation, &inputs).await?;
    let data = &inputs.values["data"];
    let invitation = installation.invite_owner(org, control_image(data)?, owner);
    tokio::pin!(invitation);
    crate::google::Gcloud::default()
        .invite_when_ready(data, org, invitation)
        .await
}

/// Install the org release and provision its logins without sending an invitation.
///
/// # Errors
/// Returns an error if the inputs are invalid or a cluster operation fails.
pub async fn install(
    org: &OrgId,
    installation: &OrgInstaller,
    inputs: &OrgInputs,
) -> anyhow::Result<()> {
    let OrgInputs {
        values: inputs,
        database,
        api_server,
    } = inputs;
    let inputs = &inputs["data"];
    let image = control_image(inputs)?;
    let provider = Provider::from_inputs(inputs)?;
    let values = org_values(inputs, provider, database, org, api_server)?;
    crate::google::Gcloud::default().org(inputs, org).await?;
    installation.install_release(org, &values).await?;
    let job_uid = installation.provision_logins(org, image, database).await?;
    installation.wait_for_trust(org).await?;
    installation.reload_control(org, &values, &job_uid).await?;
    if provider == Provider::Kind {
        installation.wait_for_public_certificate(org).await?;
    }
    Ok(())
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
    oci_chart_digest(app_chart).context("read the platform release's appChart digest")?;
    let registry = field(inputs, "registry")?;
    let pod_registry = provider.pod_registry(inputs)?;
    let registry_egress = registry_destinations(inputs)?;
    let workload_network: WorkloadNetwork = serde_json::from_str(field(inputs, "workloadNetwork")?)
        .context("decode workloadNetwork from wamn-org-inputs")?;
    let oauth_encryption: Value = serde_json::from_str(field(inputs, OAUTH_ENCRYPTION_INPUT)?)
        .context("decode the platform OAuth encryption configuration")?;
    let nats_members: NonZeroU32 = field(inputs, "natsMembers")?
        .parse()
        .context("decode natsMembers from wamn-org-inputs")?;
    let mut network_policy = json!({"apiServer": api_server, "registry": registry_egress});
    if oauth_encryption["provider"] == "gcp" {
        network_policy["gcpEncryption"] = gcp_api_destinations();
    }
    let internal_registry = pod_registry_reference(registry, pod_registry.as_ref());
    let org_registry = wamn_registry::org_registry_origin(&internal_registry, org);
    let tracing = trace_settings(inputs)?;
    let mut values = json!({
        "org": org, "base": field(inputs, "base")?, "registry": org_registry,
        "provider": provider,
        "controlName": name::control_resource(org),
        "controlAccount": name::control_service_account(org),
        "controlLoginSecret": CONTROL_SECRET,
        "orgSqlAccount": SQL_ACCOUNT,
        "networkPolicy": network_policy,
        "traceEndpoint": tracing.endpoint,
        "traceSampler": tracing.sampler,
        "traceSamplingRatio": tracing.sampling_ratio,
        "control": {
            "image": image,
            "registrySecret": if provider == Provider::Kind { name::REGISTRY_PULL } else { "" },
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
                "nats_members": nats_members,
                "registry": org_registry,
                "platform_registry": internal_registry,
                "worker_image": image,
                "chart": app_chart,
                "pod_registry": pod_registry,
                "registry_token_metadata": provider.registry_token_metadata(),
                "workload_network": workload_network,
                "oauth_encryption": oauth_encryption,
            },
        },
    });
    if provider == Provider::Gcp && wamn_registry::artifact_registry(registry).is_some() {
        values["publishAccount"] = name::publish_service_account(org).into();
        values["control"]["configuration"]["push_identity"] = crate::google::push_identity(inputs)?;
    }
    if inputs.get("controlReplicas").is_some() {
        let replicas: NonZeroU32 = field(inputs, "controlReplicas")?
            .parse()
            .context("decode controlReplicas from wamn-org-inputs")?;
        values["control"]["replicas"] = replicas.get().into();
    }
    // The platform chart writes nodeRoles only when it is on.
    if inputs.get("nodeRoles").is_some_and(|value| value == "true") {
        values["control"]["configuration"]["node_roles"] = true.into();
    }
    if inputs.get("hostCaptureThrottle").is_some() {
        values["control"]["configuration"]["host_capture_throttle"] =
            serde_json::from_str(field(inputs, "hostCaptureThrottle")?)
                .context("decode hostCaptureThrottle from wamn-org-inputs")?;
    }
    // The platform chart writes hostCoreInstances only when it is set.
    if inputs.get("hostCoreInstances").is_some() {
        let core_instances: NonZeroU32 = field(inputs, "hostCoreInstances")?
            .parse()
            .context("decode hostCoreInstances from wamn-org-inputs")?;
        values["control"]["configuration"]["host_core_instances"] = core_instances.get().into();
    }
    if inputs["logsEnabled"] == "true" {
        let endpoint: Value = serde_json::from_str(field(inputs, "logEndpoint")?)
            .context("decode logEndpoint from wamn-org-inputs")?;
        values["control"]["configuration"]["log_store"] = json!({
            "provider": "s3", "bucket": field(inputs, "logBucket")?,
            "endpoint": crate::install::log_endpoint(&endpoint)?, "region": field(inputs, "logRegion")?,
            "addressing_style": "path",
            "credential_file": format!("/etc/wamn/log-reader/{}", crate::install::READER_KEY),
        });
        values["logReader"] = json!({
            "secret": crate::install::LOGS_READER,
            "key": crate::install::READER_KEY,
        });
        let mut objects: Value = serde_json::from_str(field(inputs, "objectStore")?)
            .context("decode objectStore from wamn-org-inputs")?;
        values["networkPolicy"]["logStore"] = objects["egress"].take();
    }
    Ok(values)
}

pub(crate) fn gcp_metadata_destinations() -> [Value; 4] {
    // GKE Workload Identity endpoints for standard and Dataplane V2 clusters.
    [
        json!({"cidr": "169.254.169.252/32", "port": 988}),
        json!({"cidr": "169.254.169.252/32", "port": 987}),
        json!({"cidr": "169.254.169.254/32", "port": 80}),
        json!({"cidr": "169.254.169.254/32", "port": 8080}),
    ]
}

/// GKE Workload Identity and the restricted Google APIs for KMS and Cloud Storage.
pub fn gcp_api_destinations() -> Value {
    let restricted = json!({"cidr": "199.36.153.4/30", "port": 443});
    gcp_metadata_destinations()
        .into_iter()
        .chain([restricted])
        .collect()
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
