//! System PostgreSQL replication and endpoint connection limits.

use std::path::Path;

use anyhow::Context as _;
use serde_json::{Value, json};
use wamn_platform_install::install::infrastructure_overrides;
use wamn_platform_install::platform_install::{ChartPhase, write_chart_values};
use wamn_test_infrastructure::containers::{PLATFORM_CHART, render_platform_with};
use wamn_test_infrastructure::helm::template;

fn platform(instances: u32) -> anyhow::Result<Value> {
    let mut values: Value = serde_saphyr::from_slice(&std::fs::read(
        Path::new(PLATFORM_CHART).join("values-kind.yaml"),
    )?)?;
    values["registryEgress"] = json!([{"cidr":"192.0.2.1/32","port":5000}]);
    values["appChart"] =
        format!("oci://registry.example/wamn/app@sha256:{}", "a".repeat(64)).into();
    values["systemDatabase"]["instances"] = instances.into();
    Ok(values)
}

fn infrastructure(inputs: &Value, enabled: bool) -> anyhow::Result<Vec<Value>> {
    let chart = Path::new(PLATFORM_CHART).join("../infrastructure");
    let metadata: Value = serde_saphyr::from_slice(&std::fs::read(chart.join("Chart.yaml"))?)?;
    let mut values = if enabled {
        infrastructure_overrides(&[], inputs)?
    } else {
        let mut operators = Vec::new();
        write_chart_values(ChartPhase::InfrastructureOperators(&[]), &mut operators)?;
        serde_json::from_slice(&operators)?
    };
    values["systemDatabase"]
        .as_object_mut()
        .unwrap()
        .extend(inputs["systemDatabase"].as_object().unwrap().to_owned());
    if let Some(postgres) = inputs.get("postgres") {
        values["postgres"].clone_from(postgres);
    }
    let entry = json!({
        "chart":chart, "version":metadata["version"], "name":"wamn-infrastructure",
        "namespace":"platform", "values":values,
        "api_versions":["barmancloud.cnpg.io/v1/ObjectStore"]
    });
    let mut paths = vec!["templates/network-policies.yaml"];
    if enabled {
        paths.push("templates/system-database.yaml");
    }
    template(&entry, &paths)
}

fn poolers(values: Value) -> anyhow::Result<Vec<Value>> {
    render_platform_with(values, &["templates/system-database-poolers.yaml"])
}

#[test]
#[ignore = "requires: bin:helm"]
fn system_instances_with_backup_and_recovery() -> anyhow::Result<()> {
    let defaults: Value = serde_saphyr::from_slice(&std::fs::read(
        Path::new(PLATFORM_CHART).join("values.yaml"),
    )?)?;
    for instances in [1, 3] {
        let replicated = instances == 3;
        for (backup, recovery) in [(false, false), (true, false), (true, true)] {
            let mut values = platform(instances)?;
            if backup {
                values["postgres"]["backup"] = json!({"provider":"gcs","bucketPrefix":"example"});
            }
            if recovery {
                values["systemDatabase"]["archive"] = "restored".into();
                values["systemDatabase"]["recovery"] = json!({"archive":"original"});
            }
            let objects = infrastructure(&values, true)?;
            let cluster = objects
                .iter()
                .find(|o| o["kind"] == "Cluster")
                .context("system Cluster")?;
            let spec = &cluster["spec"];
            assert_eq!(spec["instances"], instances);
            let lease = &spec["primaryLease"];
            assert_eq!(lease["leaseDurationSeconds"], 6);
            assert_eq!(lease["renewDeadlineSeconds"], 4);
            assert_eq!(lease["retryPeriodSeconds"], 1);
            let parameters = &spec["postgresql"]["parameters"];
            assert_eq!(parameters["checkpoint_completion_target"], "0");
            assert_eq!(spec["enablePDB"], replicated);
            assert_eq!(spec["bootstrap"]["recovery"].is_object(), recovery);
            assert_eq!(spec["plugins"].is_array(), backup);
            let sync = &spec["postgresql"]["synchronous"];
            let peers = objects
                .iter()
                .find(|o| o["metadata"]["name"] == "allow-system-database-peers");
            if replicated {
                assert_eq!(sync["method"], "any");
                assert_eq!(sync["number"], 1);
                assert_eq!(sync["dataDurability"], "required");
                assert_eq!(sync["failoverQuorum"], true);
                assert_eq!(spec["affinity"]["podAntiAffinityType"], "preferred");
                let policy = &peers.context("system peer policy")?["spec"];
                let selector = &policy["podSelector"];
                assert_eq!(
                    selector["matchLabels"]["cnpg.io/cluster"],
                    cluster["metadata"]["name"]
                );
                assert_eq!(selector["matchLabels"]["cnpg.io/podRole"], "instance");
                let rule = &policy["ingress"][0];
                assert_eq!(&rule["from"][0]["podSelector"], selector);
                assert_eq!(rule["ports"][0]["port"], 8000);
            } else {
                assert!(sync.is_null() && peers.is_none());
            }
            let mut total = 0;
            let caps: Vec<_> = ["control", "apply", "applyTransaction"]
                .map(|family| defaults["postgres"]["pooler"][family]["maxDbConnections"].as_u64())
                .into();
            let rendered = poolers(values)?;
            let mut timed_poolers = Vec::new();
            for pooler in &rendered {
                let spec = &pooler["spec"];
                let pods = spec["instances"].as_u64().context("Pooler instances")?;
                assert_eq!(pods, if replicated { 2 } else { 1 });
                let strategy = &spec["deploymentStrategy"];
                if replicated {
                    assert_eq!(strategy["type"], "RollingUpdate");
                    assert_eq!(strategy["rollingUpdate"]["maxSurge"], 0);
                    assert_eq!(strategy["rollingUpdate"]["maxUnavailable"], 1);
                    let affinity = &spec["template"]["spec"]["affinity"]["podAntiAffinity"];
                    let term = &affinity["preferredDuringSchedulingIgnoredDuringExecution"][0]["podAffinityTerm"];
                    assert_eq!(term["topologyKey"], "kubernetes.io/hostname");
                    assert_eq!(
                        term["labelSelector"]["matchLabels"]["cnpg.io/poolerName"],
                        pooler["metadata"]["name"]
                    );
                } else {
                    assert_eq!(strategy["type"], "Recreate");
                }
                let params = &spec["pgbouncer"]["parameters"];
                if let Some(timeout) = params.get("idle_transaction_timeout") {
                    assert_eq!(timeout, "30");
                    let name = pooler["metadata"]["name"].as_str().context("Pooler name")?;
                    timed_poolers.push(name);
                }
                let limit = |key: &str| -> anyhow::Result<u64> {
                    Ok(params[key].as_str().context("Pooler parameter")?.parse()?)
                };
                assert_eq!(pods * limit("default_pool_size")?, 20);
                let endpoint = pods * limit("max_db_connections")?;
                assert!(caps.contains(&Some(endpoint)));
                total += endpoint;
            }
            let name = cluster["metadata"]["name"]
                .as_str()
                .context("cluster name")?;
            assert_eq!(timed_poolers, [format!("{name}-control")]);
            assert_eq!(Some(total), caps.iter().copied().sum());
            assert!(total <= 150);
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn both_install_passes_and_platform_refuse_two_instances() -> anyhow::Result<()> {
    infrastructure(&platform(1)?, false)?;
    let values = platform(2)?;
    for enabled in [false, true] {
        assert!(infrastructure(&values, enabled).is_err());
    }
    assert!(poolers(values).is_err());
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn pooler_budget_counts_rounded_limits_across_pods() -> anyhow::Result<()> {
    for cap in [1, 51, 52] {
        let mut values = platform(3)?;
        values["postgres"]["pooler"]["control"]["maxDbConnections"] = cap.into();
        assert_eq!(poolers(values).is_ok(), cap == 51);
    }
    Ok(())
}
