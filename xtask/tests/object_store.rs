//! The platform chart exposes the configured RustFS endpoint.

use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use wamn_test_infrastructure::containers::{PLATFORM_CHART, render_platform_with};

fn secret_names(objects: &[Value]) -> BTreeSet<(Option<&str>, Option<&str>)> {
    objects
        .iter()
        .filter(|object| object["kind"] == "Secret")
        .map(|secret| {
            let metadata = &secret["metadata"];
            (metadata["namespace"].as_str(), metadata["name"].as_str())
        })
        .collect()
}

#[test]
#[ignore = "requires: bin:helm"]
fn kind_object_store_renders_only_the_service_and_endpoint_slice() -> anyhow::Result<()> {
    let mut values: Value = serde_saphyr::from_slice(&std::fs::read(
        Path::new(PLATFORM_CHART).join("values-kind.yaml"),
    )?)?;
    values["objectStore"] = Value::Null;
    let disabled = render_platform_with(values.clone(), &[])?;
    values["objectStore"] = json!({
        "addressType": "IPv4",
        "address": "172.18.0.4",
        "port": 9000,
        "egress": [{"cidr": "172.18.0.4/32", "port": 9000}],
    });
    let enabled = render_platform_with(values, &[])?;
    let name = "wamn-object-store";
    assert!(
        disabled.iter().all(|object| {
            let metadata = &object["metadata"];
            metadata["name"] != name && metadata["labels"]["kubernetes.io/service-name"] != name
        }),
        "the object store is absent when disabled"
    );
    let service = enabled
        .iter()
        .find(|object| object["kind"] == "Service" && object["metadata"]["name"] == name)
        .expect("the object store Service renders");
    let slice = enabled
        .iter()
        .find(|object| {
            object["kind"] == "EndpointSlice"
                && object["metadata"]["labels"]["kubernetes.io/service-name"] == name
        })
        .expect("the Service has an EndpointSlice");
    assert_eq!(service["metadata"]["namespace"], "platform");
    assert_eq!(
        slice["metadata"]["namespace"],
        service["metadata"]["namespace"]
    );
    let port = &service["spec"]["ports"][0];
    assert_eq!(port["port"], 9000);
    assert_eq!(port["targetPort"], slice["ports"][0]["port"]);
    assert_eq!(port["name"], slice["ports"][0]["name"]);
    assert_eq!(slice["ports"][0]["port"], 9000);
    assert_eq!(slice["addressType"], "IPv4");
    assert_eq!(slice["endpoints"][0]["addresses"][0], "172.18.0.4");
    assert_eq!(secret_names(&enabled), secret_names(&disabled));
    Ok(())
}
