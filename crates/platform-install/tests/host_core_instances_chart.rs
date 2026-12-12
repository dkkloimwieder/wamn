//! The org install reads the host core instance limit that the platform chart writes.

use std::path::Path;

use serde_json::Value;
use wamn_platform_install::org::{Provider, org_values};
use wamn_test_infrastructure::containers::{PLATFORM_CHART, render_platform_with};

/// Helm reads a value as a float, so a large count must still render as an integer.
#[test]
#[ignore = "requires: bin:helm"]
fn a_large_host_core_instance_limit_reaches_the_control_settings() -> anyhow::Result<()> {
    let count = 1_000_000_u32;
    let mut values: Value = serde_saphyr::from_slice(&std::fs::read(
        Path::new(PLATFORM_CHART).join("values-kind.yaml"),
    )?)?;
    values["hostCoreInstances"] = count.into();
    let throttle = serde_json::json!({"startPercent": 35, "stopPercent": 65, "intervalMs": 250});
    values["hostCaptureThrottle"].clone_from(&throttle);
    values["registryEgress"] = serde_json::json!([{"cidr": "172.18.0.2/32", "port": 5000}]);
    values["appChart"] =
        format!("oci://registry.example/wamn/app@sha256:{}", "a".repeat(64)).into();
    let objects = render_platform_with(values, &["templates/org-provisioning.yaml"])?;
    let inputs = &objects
        .iter()
        .find(|object| {
            object["kind"] == "ConfigMap" && object["metadata"]["name"] == "wamn-org-inputs"
        })
        .expect("the org inputs render")["data"];
    let triple = wamn_registry::Triple::new("acme".parse()?, "prod".parse()?, "billing".parse()?);
    let database =
        wamn_postgres::database::connection_for(&triple, &"abcd1234".parse()?, "acme--prod");

    let values = org_values(inputs, Provider::Kind, &database, &triple.org, &[])?;

    assert_eq!(
        values["control"]["configuration"]["host_capture_throttle"],
        throttle
    );
    assert_eq!(
        values["control"]["configuration"]["host_core_instances"],
        count
    );
    Ok(())
}
