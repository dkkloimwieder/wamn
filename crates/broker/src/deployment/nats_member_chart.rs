//! Compare NATS member addresses and store configuration with the platform chart.

use std::{fs, num::NonZeroU32};

use anyhow::{Context as _, ensure};
use async_nats::ServerAddr;
use serde_json::Value;
use wamn_test_infrastructure::containers::{PLATFORM_CHART, render_platform_with};

use super::member_addresses;

#[test]
#[ignore = "requires: bin:helm"]
fn member_addresses_match_platform_chart() -> anyhow::Result<()> {
    const STORE_CLASS: &str = "/nats/config/jetstream/fileStore/pvc/storageClassName";
    let base_values: Value = serde_saphyr::from_slice(&fs::read(
        std::path::Path::new(PLATFORM_CHART).join("values.yaml"),
    )?)
    .context("read the base platform values")?;
    let mut found_provider = false;
    for entry in fs::read_dir(PLATFORM_CHART)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("values-") || !name.ends_with(".yaml") {
            continue;
        }
        found_provider = true;
        let path = entry.path();
        let values: Value = serde_saphyr::from_slice(&fs::read(&path)?)
            .with_context(|| format!("read platform values from {}", path.display()))?;
        let provider_store_class = values.pointer(STORE_CLASS);
        let store_class = if name == "values-gcp.yaml" {
            provider_store_class
        } else {
            provider_store_class.or_else(|| base_values.pointer(STORE_CLASS))
        }
        .and_then(Value::as_str)
        .with_context(|| format!("read the NATS file store class for {name}"))?
        .to_owned();
        let objects = render_platform_with(values, &[])
            .with_context(|| format!("render the platform with {name}"))?;
        assert_nats_configuration(&objects, &store_class)
            .with_context(|| format!("read NATS objects from the platform with {name}"))?;
    }
    ensure!(
        found_provider,
        "no platform provider values files in {PLATFORM_CHART}"
    );
    Ok(())
}

fn assert_nats_configuration(objects: &[Value], store_class: &str) -> anyhow::Result<()> {
    let inputs = &rendered(objects, "ConfigMap", "wamn-org-inputs")?["data"];
    let url = inputs["natsUrl"].as_str().context("scheduler NATS URL")?;
    let scheduler: ServerAddr = url.parse()?;
    let (service, cluster_domain) = scheduler
        .host()
        .split_once(".svc.")
        .context("NATS Service DNS suffix")?;
    let (service, namespace) = service.split_once('.').context("NATS Service namespace")?;
    let client_service = objects
        .iter()
        .find(|object| {
            object["kind"] == "Service"
                && object["metadata"]["namespace"] == namespace
                && object["metadata"]["name"] == service
        })
        .with_context(|| format!("missing rendered Service {namespace}/{service}"))?;
    let selector = &client_service["spec"]["selector"];
    let stateful_set = objects
        .iter()
        .find(|object| {
            object["kind"] == "StatefulSet"
                && object["metadata"]["namespace"] == namespace
                && object["spec"]["selector"]["matchLabels"] == *selector
        })
        .context("NATS StatefulSet")?;
    let name = stateful_set["metadata"]["name"]
        .as_str()
        .context("NATS StatefulSet name")?;
    let spec = &stateful_set["spec"];
    let headless = spec["serviceName"]
        .as_str()
        .context("NATS headless Service name")?;
    let headless_service = rendered(objects, "Service", headless)?;
    assert_eq!(headless_service["metadata"]["namespace"], namespace);
    assert_eq!(headless_service["spec"]["clusterIP"], "None");
    assert_eq!(&headless_service["spec"]["selector"], selector);
    let replicas = spec["replicas"]
        .as_u64()
        .context("NATS StatefulSet replica count")?;
    let start = match spec["ordinals"].get("start") {
        Some(start) => start.as_u64().context("NATS StatefulSet start ordinal")?,
        None => 0,
    };
    let count: NonZeroU32 = inputs["natsMembers"]
        .as_str()
        .context("NATS member count")?
        .parse()?;
    assert_eq!(u64::from(count.get()), replicas);

    let pod = &spec["template"]["spec"];
    let nats = named(&pod["containers"], "nats")?;
    let store_mount = nats["volumeMounts"]
        .as_array()
        .context("NATS volume mounts")?
        .iter()
        .find(|mount| mount["mountPath"] == "/data")
        .context("NATS JetStream file store mount")?;
    let claim_name = store_mount["name"]
        .as_str()
        .context("NATS file store mount name")?;
    let store_claim = spec["volumeClaimTemplates"]
        .as_array()
        .context("NATS claim templates")?
        .iter()
        .find(|claim| claim["metadata"]["name"] == claim_name)
        .context("NATS file store claim template")?;
    ensure!(
        store_claim["spec"]["storageClassName"] == store_class,
        "NATS file store claim {claim_name} uses {}, expected {store_class}",
        store_claim["spec"]["storageClassName"]
    );
    let port = named(&nats["ports"], "nats")?["containerPort"]
        .as_u64()
        .context("NATS client port")?;
    let volumes = &pod["volumes"];
    let secret = named(volumes, "nats-tls")?["secret"]["secretName"]
        .as_str()
        .context("NATS client TLS Secret name")?;
    let certificate = objects
        .iter()
        .find(|object| {
            object["kind"] == "Certificate"
                && object["metadata"]["namespace"] == namespace
                && object["spec"]["secretName"] == secret
        })
        .context("NATS client Certificate")?;
    let dns_names = certificate["spec"]["dnsNames"]
        .as_array()
        .context("NATS Certificate DNS names")?;
    let domain = format!("{headless}.{namespace}.svc.{cluster_domain}");
    let mut expected = Vec::new();
    for ordinal in start..start + replicas {
        let pod_name = format!("{name}-{ordinal}");
        let host = format!("{pod_name}.{domain}");
        assert!(
            dns_names.iter().filter_map(Value::as_str).any(|dns_name| {
                dns_name == host || dns_name.strip_prefix("*.") == Some(domain.as_str())
            }),
            "NATS Certificate does not cover {host}"
        );
        expected.push((pod_name, format!("{}://{host}:{port}", scheduler.scheme())));
    }
    assert_eq!(
        member_addresses(&scheduler, count)?.collect::<Vec<_>>(),
        expected
    );

    let config_name = named(volumes, "config")?["configMap"]["name"]
        .as_str()
        .context("NATS configuration ConfigMap name")?;
    let config = rendered(objects, "ConfigMap", config_name)?;
    let server_name = config["data"]["nats.conf"]
        .as_str()
        .context("NATS configuration")?
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find_map(|(key, value)| {
            (key.trim().trim_matches('"') == "server_name")
                .then(|| value.trim().trim_end_matches(','))
        })
        .and_then(|value| value.strip_prefix('$'))
        .context("NATS server name environment variable")?;
    let env = &nats["env"];
    let pod_name = named(env, server_name)?["value"]
        .as_str()
        .and_then(|value| value.strip_prefix("$(")?.strip_suffix(')'))
        .context("server name references the pod name environment variable")?;
    assert_eq!(
        named(env, pod_name)?["valueFrom"]["fieldRef"]["fieldPath"],
        "metadata.name"
    );
    Ok(())
}

fn rendered<'a>(objects: &'a [Value], type_: &str, name: &str) -> anyhow::Result<&'a Value> {
    objects
        .iter()
        .find(|object| object["kind"] == type_ && object["metadata"]["name"] == name)
        .with_context(|| format!("missing rendered {type_} {name}"))
}

fn named<'a>(items: &'a Value, name: &str) -> anyhow::Result<&'a Value> {
    items
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["name"] == name)
        .with_context(|| format!("missing {name} in the rendered NATS pod"))
}
