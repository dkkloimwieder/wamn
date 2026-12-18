//! Render the environment host's settings and deployment.

use std::{collections::BTreeSet, fs, path::Path};

use anyhow::Context as _;
use serde_json::{Value, json};
use wamn_env::env::ensure::host_values;
use wamn_env::platform_env::HostCapacity;
use wamn_registry::name;
use wamn_test_infrastructure::helm::template;

#[test]
#[ignore = "requires: bin:helm"]
fn object_store_adds_only_its_host_setting_and_egress_policy() -> anyhow::Result<()> {
    let org = "sample".parse()?;
    let env = "dev".parse()?;
    let namespace = name::env_key(&org, &env);
    let host = name::env_host_name(&org, &env);
    let origin = "http://wamn-object-store.platform.svc.cluster.local:9000";
    let destinations = json!([
        {"cidr": "172.18.0.4/32", "port": 9000},
        {"cidr": "fd00::4/128", "port": 9001},
    ]);
    let object_store = json!({"origin": origin, "egress": destinations});
    let policy_name = format!("{host}-allow-host-to-object-store");
    let settings_name = format!("{host}-settings");

    for object_store in [None, Some(&object_store)] {
        let objects = template(
            &host_render(
                &org,
                &env,
                object_store,
                HostCapacity {
                    host_pods: 1,
                    guest_pool_size: 32,
                },
            )?,
            &[],
        )?;
        let settings = objects
            .iter()
            .find(|object| {
                object["kind"] == "ConfigMap" && object["metadata"]["name"] == settings_name
            })
            .context("rendered host settings")?;
        let settings: Value = serde_json::from_str(
            settings["data"]["settings.json"]
                .as_str()
                .context("host settings JSON")?,
        )?;
        assert_eq!(settings["guest_pool_size"], 32);
        let policy = objects.iter().find(|object| {
            object["kind"] == "NetworkPolicy" && object["metadata"]["name"] == policy_name
        });
        if object_store.is_some() {
            assert_eq!(settings["object_store_origin"], origin);
            let policy = policy.context("rendered host object store policy")?;
            assert_eq!(policy["metadata"]["namespace"], namespace);
            let spec = &policy["spec"];
            let deployment = objects
                .iter()
                .find(|object| object["kind"] == "Deployment")
                .context("rendered host Deployment")?;
            let pod_labels = &deployment["spec"]["template"]["metadata"]["labels"];
            let selector = &spec["podSelector"];
            assert_eq!(selector, &deployment["spec"]["selector"]);
            let match_labels = selector["matchLabels"]
                .as_object()
                .context("host selector labels")?;
            assert!(
                match_labels
                    .iter()
                    .all(|(key, value)| pod_labels[key] == *value)
            );
            assert_eq!(spec["policyTypes"], json!(["Egress"]));

            let expected: BTreeSet<_> = destinations
                .as_array()
                .context("configured destinations")?
                .iter()
                .map(|pair| (pair["cidr"].as_str(), Some("TCP"), pair["port"].as_u64()))
                .collect();
            let mut allowed = BTreeSet::new();
            for rule in spec["egress"].as_array().context("host egress rules")? {
                let peers = rule["to"]
                    .as_array()
                    .filter(|peers| !peers.is_empty())
                    .context("object store peers")?;
                let ports = rule["ports"]
                    .as_array()
                    .filter(|ports| !ports.is_empty())
                    .context("object store ports")?;
                for peer in peers {
                    for port in ports {
                        assert!(port.get("endPort").is_none());
                        allowed.insert((
                            peer["ipBlock"]["cidr"].as_str(),
                            port["protocol"].as_str(),
                            port["port"].as_u64(),
                        ));
                    }
                }
            }
            assert_eq!(allowed, expected);
        } else {
            assert!(settings.get("object_store_origin").is_none());
            assert!(policy.is_none());
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn fractional_drain_delay_rounds_the_minimum_bound_up() -> anyhow::Result<()> {
    let mut render = host_render(
        &"sample".parse()?,
        &"dev".parse()?,
        None,
        HostCapacity::default(),
    )?;
    render["values"]["runtime-operator"]["runtime"]["drainDelaySeconds"] = json!(5.5);
    render["values"]["drainBoundSeconds"] = json!(18);
    assert!(template(&render, &[]).is_err());

    render["values"]["drainBoundSeconds"] = json!(19);
    let objects = template(&render, &[])?;
    let pod = &objects
        .iter()
        .find(|object| object["kind"] == "Deployment")
        .context("rendered host Deployment")?["spec"]["template"]["spec"];
    assert_eq!(pod["terminationGracePeriodSeconds"], 19);
    assert!(
        pod["containers"]
            .as_array()
            .context("rendered host containers")?
            .iter()
            .filter_map(|container| container["args"].as_array())
            .flatten()
            .any(|arg| arg == "--drain-delay=5.5s")
    );
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn host_pods_sets_the_number_of_host_pods() -> anyhow::Result<()> {
    let capacity = HostCapacity {
        host_pods: 2,
        ..HostCapacity::default()
    };
    let objects = template(
        &host_render(&"sample".parse()?, &"dev".parse()?, None, capacity)?,
        &[],
    )?;
    let deployment = objects
        .iter()
        .find(|object| object["kind"] == "Deployment")
        .context("rendered host Deployment")?;
    assert_eq!(deployment["spec"]["replicas"], capacity.host_pods);
    Ok(())
}

fn host_render(
    org: &wamn_registry::OrgId,
    env: &wamn_registry::EnvName,
    object_store: Option<&Value>,
    capacity: HostCapacity,
) -> anyhow::Result<Value> {
    let namespace = name::env_key(org, env);
    let host = name::env_host_name(org, env);
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/charts/env");
    let metadata: Value = serde_saphyr::from_slice(&fs::read(chart.join("Chart.yaml"))?)?;
    let values = host_values(
        org,
        env,
        &namespace,
        &format!("registry.example/host:test@sha256:{}", "a".repeat(64)),
        30,
        capacity,
        json!({"reports": {"cluster": "reports-db", "stream": "reports-events", "logins": {}}})
            .as_object()
            .context("test projects")?,
        "tls://nats.example:4222",
        "https://identity.example",
        8080_u16.try_into()?,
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
        object_store,
        false,
        None,
        None,
    );
    Ok(json!({
        "chart": chart, "version": metadata["version"], "name": host,
        "namespace": wamn_kubernetes::helm::org_release_namespace(&namespace), "values": values,
    }))
}

#[test]
#[ignore = "requires: bin:helm"]
fn collection_disables_host_otlp_logs_independently_of_registry_auth() -> anyhow::Result<()> {
    for enabled in [false, true] {
        let store = json!({"origin":"http://store.example:9000", "logsEnabled":enabled});
        let mut render = host_render(
            &"sample".parse()?,
            &"dev".parse()?,
            Some(&store),
            HostCapacity::default(),
        )?;
        for metadata in [false, true] {
            render["values"]["registryTokenMetadata"] = metadata.into();
            let objects = template(&render, &[])?;
            let deployment = objects
                .iter()
                .find(|object| object["kind"] == "Deployment")
                .context("rendered host Deployment")?;
            let env = deployment["spec"]["template"]["spec"]["containers"]
                .as_array()
                .context("host containers")?
                .iter()
                .filter_map(|container| container["env"].as_array())
                .find(|env| {
                    env.iter().any(|var| {
                        var["name"] == "OTEL_SERVICE_NAME" && var["value"] == "wamn-host"
                    })
                })
                .context("host environment")?;
            let exporter = env.iter().find(|var| var["name"] == "OTEL_LOGS_EXPORTER");
            assert_eq!(
                exporter.map(|var| &var["value"]),
                enabled.then_some(&json!("none"))
            );
        }
    }
    Ok(())
}
