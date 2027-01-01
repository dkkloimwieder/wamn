//! Helm installation of the shared platform.

use std::{io::Write, net::IpAddr, path::Path, time::Duration};

use anyhow::Context as _;
use serde_json::{Value, json};
use tokio::time::Instant;
use wamn_kubernetes::{Target, helm, org_resources};
use wamn_registry::configuration::HOST_HTTP_PORT;

use crate::org_install::{ENV_SQL_COMPONENT, SYSTEM_SQL_CONFIG};
use crate::provision_org::SQL_ACCOUNT;

const INFRASTRUCTURE_RELEASE: &str = "wamn-infrastructure";
const CERT_MANAGER_WEBHOOK: &str = "wamn-infrastructure-cert-manager-webhook";
const CNPG_WEBHOOK: &str = "cnpg-validating-webhook-configuration";
const TRUST_MANAGER_WEBHOOK: &str = "trust-manager";
/// The Helm release that owns the shared platform resources.
pub const PLATFORM_RELEASE: &str = "wamn";
const ROLLOUT_TIMEOUT: Duration = Duration::from_mins(16);
const EXCLUDED_IPV4_RANGES: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

fn set_platform_sql_names(values: &mut Value) {
    values["systemSqlName"] = SYSTEM_SQL_CONFIG.into();
    values["orgSqlAccount"] = SQL_ACCOUNT.into();
}

/// Set the fixed values for the platform chart.
pub(crate) fn set_platform_values(values: &mut Value) {
    set_platform_sql_names(values);
    values["gcpEdgeEgress"] = crate::org::gcp_api_destinations();
    values["workloadNetwork"] = json!({
        "hostHttpPort": HOST_HTTP_PORT,
        "excludedIpv4Ranges": EXCLUDED_IPV4_RANGES,
    });
}

/// Build the infrastructure overrides for the selected install phase.
pub(crate) fn infrastructure_values(api_server: &[Value], enabled: bool) -> Value {
    let mut values = json!({
        "apiServer": api_server,
        "trust-manager": {"enabled": enabled},
        "plugin-barman-cloud": {"enabled": enabled},
        "systemDatabase": {"enabled": enabled},
        "envSqlComponent": ENV_SQL_COMPONENT,
    });
    set_platform_sql_names(&mut values);
    values
}

/// Inputs for the chart values of an install phase.
#[derive(Debug)]
pub enum ChartPhase<'a> {
    /// Install the infrastructure operators before their webhooks are ready.
    InfrastructureOperators(&'a [Value]),
    /// Install the full infrastructure release after the webhooks are ready.
    Infrastructure(&'a [Value]),
    /// Install the shared platform with its deployment overrides.
    Platform(Value),
}

/// Write the resolved Helm values for an install phase as JSON.
///
/// # Errors
/// Returns an error if the values cannot be written.
pub fn write_chart_values(phase: ChartPhase<'_>, output: impl Write) -> anyhow::Result<()> {
    let values = match phase {
        ChartPhase::InfrastructureOperators(api_server) => infrastructure_values(api_server, false),
        ChartPhase::Infrastructure(api_server) => infrastructure_values(api_server, true),
        ChartPhase::Platform(mut overrides) => {
            set_platform_values(&mut overrides);
            overrides
        }
    };
    serde_json::to_writer(output, &values).context("write resolved Helm values")
}

/// Render the first infrastructure pass, so that Helm refuses wrong values before any change.
pub(crate) async fn check_infrastructure(
    charts: &Path,
    values: &Path,
    api_server: &[Value],
) -> anyhow::Result<()> {
    let chart_values =
        tempfile::NamedTempFile::new().context("create resolved infrastructure values")?;
    write_chart_values(
        ChartPhase::InfrastructureOperators(api_server),
        chart_values.as_file(),
    )?;
    helm::run(&[
        "template".as_ref(),
        INFRASTRUCTURE_RELEASE.as_ref(),
        charts.join("infra").as_os_str(),
        "--values".as_ref(),
        values.as_os_str(),
        "--values".as_ref(),
        chart_values.path().as_os_str(),
    ])
    .await
    .context("render the infrastructure chart")?;
    Ok(())
}

/// When the caller waits for the Cluster, wait for all other workloads
/// before adding the database resources in the last pass.
/// Return the deadline shared by the Certificates and both Cluster waits.
pub(crate) async fn install_infrastructure(
    target: &Target,
    charts: &Path,
    values: &Path,
    api_server: &[Value],
    overrides: &Value,
    overlap: bool,
) -> anyhow::Result<Option<Instant>> {
    let infrastructure = charts.join("infra");
    let chart_values =
        tempfile::NamedTempFile::new().context("create resolved infrastructure values")?;
    let values = &[values, chart_values.path()];
    let (cert_manager_configured, cnpg_configured) = tokio::try_join!(
        org_resources::webhook_configured(target, CERT_MANAGER_WEBHOOK),
        org_resources::webhook_configured(target, CNPG_WEBHOOK),
    )?;
    // Helm resolves resource types before it applies the release. Install the
    // Certificate and Cluster definitions and their webhooks in the first pass.
    if !cert_manager_configured || !cnpg_configured {
        write_chart_values(
            ChartPhase::InfrastructureOperators(api_server),
            chart_values.as_file(),
        )?;
        upgrade(target, &infrastructure, INFRASTRUCTURE_RELEASE, values).await?;
        tokio::try_join!(
            org_resources::wait_for_webhook_ca(target, CERT_MANAGER_WEBHOOK, ROLLOUT_TIMEOUT),
            org_resources::wait_for_webhook_ca(target, CNPG_WEBHOOK, ROLLOUT_TIMEOUT),
        )?;
    }
    if overlap
        || (!overrides["systemDatabase"]["bucket"].is_null()
            && !wamn_kubernetes::deployment_components::object_store_defined(target).await?)
    {
        // The plugin templates install the ObjectStore CRD after cert-manager starts.
        let mut plugin = infrastructure_values(api_server, true);
        plugin["systemDatabase"]["enabled"] = false.into();
        serde_json::to_writer(std::fs::File::create(chart_values.path())?, &plugin)?;
        upgrade(target, &infrastructure, INFRASTRUCTURE_RELEASE, values).await?;
    }
    serde_json::to_writer(std::fs::File::create(chart_values.path())?, overrides)?;
    let deadline = if overlap {
        let deadline = Instant::now() + ROLLOUT_TIMEOUT;
        helm::upgrade(
            target,
            &target.namespace,
            &infrastructure,
            INFRASTRUCTURE_RELEASE,
            values,
            helm::Wait::None,
            helm::Install::CreateNamespace,
        )
        .await
        .with_context(|| format!("install or upgrade {INFRASTRUCTURE_RELEASE}"))?;
        target
            .wait_release_certificates(INFRASTRUCTURE_RELEASE, deadline)
            .await?;
        Some(deadline)
    } else {
        upgrade(target, &infrastructure, INFRASTRUCTURE_RELEASE, values).await?;
        None
    };
    org_resources::wait_for_webhook_ca(target, TRUST_MANAGER_WEBHOOK, ROLLOUT_TIMEOUT).await?;
    Ok(deadline)
}

pub(crate) async fn install_platform(
    target: &Target,
    charts: &Path,
    values: &Path,
    overrides: Value,
) -> anyhow::Result<()> {
    let chart_values =
        tempfile::NamedTempFile::new().context("create a file for the resolved platform values")?;
    write_chart_values(ChartPhase::Platform(overrides), chart_values.as_file())?;
    org_resources::wait_for_webhook_ca(target, TRUST_MANAGER_WEBHOOK, ROLLOUT_TIMEOUT).await?;
    upgrade(
        target,
        &charts.join("platform"),
        PLATFORM_RELEASE,
        &[values, chart_values.path()],
    )
    .await?;
    org_resources::wait_for_public_root(target, "hosts", "identity-ca", ROLLOUT_TIMEOUT).await
}

/// Resolve the published application chart reference used by the platform.
pub fn app_chart_reference(
    chart_reference: &Path,
    chart_directory: &Path,
) -> anyhow::Result<String> {
    let reference = chart_reference
        .to_str()
        .context("chart reference must be UTF-8")?;
    if reference.starts_with("oci://") {
        Ok(reference.into())
    } else {
        let path = chart_directory.join("chart.ref");
        let local_reference = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "read {} from a bundle built by cargo xtask build-platform",
                path.display()
            )
        })?;
        let reference = local_reference.trim();
        let (_, digest) = reference
            .strip_prefix("oci://")
            .and_then(|reference| reference.rsplit_once('@'))
            .filter(|(repository, _)| !repository.is_empty())
            .with_context(|| {
                format!(
                    "{} must contain an OCI chart reference pinned by digest",
                    path.display()
                )
            })?;
        digest
            .parse::<wamn_digest::Digest>()
            .with_context(|| format!("invalid OCI chart digest in {}", path.display()))?;
        Ok(reference.into())
    }
}

/// Read the explicit registry destinations or derive them from the registry endpoint.
pub fn registry_egress(path: &Path) -> anyhow::Result<serde_json::Value> {
    let mut values = read_values(path)?;
    registry_destinations(&mut values)
}

pub(crate) fn read_values(path: &Path) -> anyhow::Result<Value> {
    let read_context = || format!("read platform values from {}", path.display());
    let file = std::fs::File::open(path).with_context(read_context)?;
    serde_saphyr::from_reader_with_options(file, serde_saphyr::options! { with_snippet: false })
        .map_err(|_| anyhow::anyhow!(read_context()))
}

fn registry_destinations(values: &mut Value) -> anyhow::Result<Value> {
    if let Some(egress) = values
        .get_mut("registryEgress")
        .filter(|egress| !egress.is_null())
    {
        let destinations = egress
            .as_array()
            .context("registryEgress must be a list of CIDR and TCP port pairs")?;
        if !destinations.is_empty() {
            return Ok(egress.take());
        }
    }

    let endpoint = &values["registryEndpoint"];
    let address: IpAddr = endpoint["address"]
        .as_str()
        .context("set registryEgress or supply an IP address in registryEndpoint.address")?
        .parse()
        .context("registryEndpoint.address must be an IP address to derive registryEgress")?;
    let port = endpoint["port"]
        .as_u64()
        .filter(|port| (1..=u64::from(u16::MAX)).contains(port))
        .context("registryEndpoint.port must be a valid TCP port to derive registryEgress")?;
    let prefix = if address.is_ipv4() { 32 } else { 128 };
    Ok(serde_json::json!([{"cidr": format!("{address}/{prefix}"), "port": port}]))
}

pub(crate) async fn upgrade(
    target: &Target,
    chart: &Path,
    release: &str,
    values: &[&Path],
) -> anyhow::Result<()> {
    helm::upgrade(
        target,
        &target.namespace,
        chart,
        release,
        values,
        helm::Wait::Platform {
            timeout: ROLLOUT_TIMEOUT,
            jobs: release == PLATFORM_RELEASE,
        },
        if release == INFRASTRUCTURE_RELEASE {
            helm::Install::CreateNamespace
        } else {
            helm::Install::ExistingNamespace
        },
    )
    .await
    .with_context(|| format!("install or upgrade {release}"))
}
