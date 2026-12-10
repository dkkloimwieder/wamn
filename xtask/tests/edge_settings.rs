//! Render the edge settings and refuse renewal at or above the host drain delay.

use anyhow::Context as _;
use serde_json::{Value, json};
use wamn_env::env::ensure::host_values;
use wamn_env::platform_env::HostCapacity;
use wamn_registry::{configuration::HOST_HTTP_PORT, name};
use wamn_test_infrastructure::containers::render_platform_with;
use wamn_test_infrastructure::helm::template;

#[test]
#[ignore = "requires: bin:helm"]
fn edge_renewal_is_below_the_host_drain_delay() -> anyhow::Result<()> {
    let org = "sample".parse()?;
    let env = "dev".parse()?;
    let namespace = name::env_key(&org, &env);
    let values = host_values(
        &org,
        &env,
        &namespace,
        &format!("registry.example/host:test@sha256:{}", "a".repeat(64)),
        30,
        HostCapacity {
            host_pods: 1,
            guest_pool_size: 32,
        },
        json!({"reports": {"cluster": "reports-db", "stream": "reports-events", "logins": {}}})
            .as_object()
            .context("test projects")?,
        "tls://nats.example:4222",
        "https://identity.example",
        HOST_HTTP_PORT.try_into()?,
        false,
        false,
        &[],
        &Value::Null,
        "workflow-inbox",
        &wamn_platform_install::org::TraceSettings {
            endpoint: "http://collector.example:4317".into(),
            sampler: "always_on".into(),
            sampling_ratio: "1".into(),
        },
        None,
        false,
    );
    let chart = concat!(env!("CARGO_MANIFEST_DIR"), "/../deploy/charts/env");
    let metadata: Value =
        serde_saphyr::from_str(include_str!("../../deploy/charts/env/Chart.yaml"))?;
    let mut entry = json!({
        "chart": chart, "version": metadata["version"], "name": name::env_host_name(&org, &env),
        "namespace": namespace, "values": values,
    });
    let host = template(&entry, &[])?;
    let drain = host
        .iter()
        .filter_map(|object| object["spec"]["template"]["spec"]["containers"].as_array())
        .flatten()
        .filter_map(|container| container["args"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .find_map(|arg| arg.strip_prefix("--drain-delay=")?.strip_suffix('s'))
        .context("environment chart host drain delay")?;
    let drain: u64 = drain.parse()?;
    entry["values"]["runtime-operator"] = json!({"runtime": {"drainDelaySeconds": drain - 1}});
    assert!(template(&entry, &[]).is_err());
    for (values, expected) in [
        (json!({}), 3),
        (
            json!({"edge": {"upstreamConnectionRenewalSeconds": drain - 1}}),
            drain - 1,
        ),
    ] {
        let objects = render_platform_with(values, &["templates/edge-configmap.yaml"])?;
        let data = objects
            .iter()
            .find_map(|object| object["data"]["web.json"].as_str())
            .context("rendered web settings")?;
        let settings: Value = serde_json::from_str(data)?;
        assert_eq!(settings["upstream_connection_renewal_seconds"], expected);
    }
    for invalid in [drain, drain + 1] {
        assert!(
            render_platform_with(
                json!({"edge": {"upstreamConnectionRenewalSeconds": invalid}}),
                &["templates/edge-configmap.yaml"],
            )
            .is_err()
        );
    }
    Ok(())
}
