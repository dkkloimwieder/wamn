//! Order infrastructure, shared platform and log collection installation.

use std::{
    net::{IpAddr, SocketAddr},
    path::Path,
};

use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use wamn_kubernetes::{Target, org_resources};

use crate::org_install::api_destinations;
use crate::platform_install::{install_infrastructure, install_platform, read_values, upgrade};

/// The collector release and its namespace.
pub const LOGS: &str = "wamn-logs";
/// The operator-supplied S3 writer Secret.
pub const LOGS_WRITER: &str = "wamn-logs-writer";
/// Environment variables read by the S3 output.
pub const WRITER_KEYS: [&str; 2] = ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"];

fn covers(rule: &Value, address: IpAddr, port: u16) -> bool {
    if rule["port"].as_u64() != Some(u64::from(port)) {
        return false;
    }
    let Some((network, prefix)) = rule["cidr"].as_str().and_then(|s| s.split_once('/')) else {
        return false;
    };
    let (Ok(network), Ok(bits)) = (network.parse::<IpAddr>(), prefix.parse::<u32>()) else {
        return false;
    };
    let shared_bits = match (address, network) {
        (IpAddr::V4(ip), IpAddr::V4(net)) => (ip.to_bits() ^ net.to_bits()).leading_zeros(),
        (IpAddr::V6(ip), IpAddr::V6(net)) => (ip.to_bits() ^ net.to_bits()).leading_zeros(),
        _ => return false,
    };
    bits <= shared_bits && prefix.bytes().all(|b| b.is_ascii_digit())
}

/// Resolve the collector inputs for deployment and preflight.
pub fn logs_values(
    charts: &Path,
    values: &Value,
    api_server: &[Value],
) -> anyhow::Result<Option<Value>> {
    let Some(logs) = values.get("logs") else {
        return Ok(None);
    };
    ensure!(logs.is_object(), "logs must be a mapping");
    match logs.get("enabled") {
        None | Some(Value::Bool(false)) => return Ok(None),
        Some(Value::Bool(true)) => {}
        _ => anyhow::bail!("logs.enabled must be a boolean"),
    }
    let defaults = read_values(&charts.join("platform/values.yaml"))?;
    let setting = |key: &str| {
        logs.get(key)
            .unwrap_or(&defaults["logs"][key])
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .with_context(|| format!("logs.{key} is required when logs.enabled is true"))
    };
    let store = &values["objectStore"];
    let address: IpAddr = store["address"]
        .as_str()
        .context("objectStore.address is required for the logs endpoint")?
        .parse()
        .context("objectStore.address must be an IP address for the logs endpoint")?;
    let port = store["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0)
        .context("objectStore.port is required for the logs endpoint")?;
    let egress = store["egress"]
        .as_array()
        .filter(|rules| !rules.is_empty())
        .context("objectStore.egress is required for logs")?;
    ensure!(
        egress.iter().any(|rule| covers(rule, address, port)),
        "objectStore.egress must include a CIDR covering {address} on TCP port {port} for logs"
    );
    Ok(Some(json!({
        "clusterName": setting("clusterName")?,
        "objectStore": {"bucket": setting("bucket")?, "endpoint": format!("http://{}", SocketAddr::new(address,port))},
        "buffer": {"storeDirLimitSize": setting("storeDirLimitSize")?, "uploadTimeout": setting("uploadTimeout")?},
        "egress": egress,
        "apiServer": api_server,
    })))
}

/// Install the selected releases in dependency order.
pub async fn install(
    installer: &Target,
    charts: &Path,
    values: &Path,
    infrastructure: bool,
    app_chart: &str,
    registry_egress: Option<Value>,
    deploy_logs: bool,
) -> anyhow::Result<()> {
    let api_server =
        api_destinations(org_resources::api_addresses(installer.client.client()).await?)?;
    let logs = logs_values(charts, &read_values(values)?, &api_server)?;
    let collector = if let Some(mut overrides) = logs {
        let mut collector = installer.clone();
        collector.namespace = LOGS.into();
        collector.client.namespace = LOGS.into();
        ensure!(
            org_resources::namespace_exists(installer, LOGS).await?,
            "logs require namespace {LOGS}"
        );
        let (present, revision) = collector
            .client
            .secret_key_presence(LOGS_WRITER, &WRITER_KEYS)
            .await
            .with_context(|| format!("logs require Secret {LOGS}/{LOGS_WRITER}"))?;
        ensure!(
            present,
            "Secret {LOGS}/{LOGS_WRITER} requires {}",
            WRITER_KEYS.join(" and ")
        );
        // Restart pods when the bundled config, environment or writer changes.
        let inputs = serde_json::to_vec(&(app_chart, &overrides, revision))?;
        overrides["fluent-bit"]["podAnnotations"]["wamn.dev/logs-revision"] =
            wamn_digest::bytes_sha256(&inputs).to_string().into();
        Some((collector, overrides))
    } else {
        None
    };
    if infrastructure {
        install_infrastructure(installer, charts, values, &api_server).await?;
    }
    if let Some(registry_egress) = registry_egress {
        let overrides = json!({
            "appChart": app_chart,
            "registryEgress": registry_egress,
            "apiServer": api_server,
        });
        install_platform(installer, charts, values, overrides).await?;
    }
    if deploy_logs && let Some((collector, overrides)) = collector {
        let logs_file = tempfile::NamedTempFile::new()?;
        serde_json::to_writer(logs_file.as_file(), &overrides)?;
        upgrade(&collector, &charts.join("logs"), LOGS, &[logs_file.path()]).await?;
    }
    Ok(())
}

#[test]
fn logs_require_address_and_port_in_the_same_rule() {
    let charts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/charts");
    for (address, network, other) in [
        ("192.0.2.19", "192.0.2.16/28", "192.0.2.0/28"),
        ("2001:db8::19", "2001:db8::/64", "2001:db8:1::/64"),
    ] {
        let mut values = json!({
            "logs":{"enabled":true,"clusterName":"local","bucket":"logs","storeDirLimitSize":"64M"},
            "objectStore":{"address":address,"port":9000,"egress":[
                {"cidr":other,"port":9000},{"cidr":network,"port":9001}
            ]}
        });
        assert!(logs_values(&charts, &values, &[]).is_err());
        values["objectStore"]["egress"][1]["port"] = json!(9000);
        assert!(logs_values(&charts, &values, &[]).unwrap().is_some());
    }
}
