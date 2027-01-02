//! Platform settings passed to the infrastructure and org charts.

use std::path::Path;

use serde_json::Value;
use wamn_platform_install::org::{Provider, org_values};
use wamn_test_infrastructure::containers::{PLATFORM_CHART, render_platform_with};

#[test]
#[ignore = "requires: bin:helm"]
fn operators_and_control_prefer_separate_nodes() -> anyhow::Result<()> {
    use serde_json::json;
    use wamn_platform_install::install::infrastructure_overrides;
    use wamn_test_infrastructure::helm::template;

    // Helm merges maps across values files and replaces lists and scalars.
    fn merge_values(base: &mut Value, overrides: Value) {
        match (base, overrides) {
            (Value::Object(base), Value::Object(overrides)) => {
                for (name, value) in overrides {
                    merge_values(base.entry(name).or_insert(Value::Null), value);
                }
            }
            (base, value) => *base = value,
        }
    }

    let charts = Path::new(PLATFORM_CHART).parent().unwrap();
    let infrastructure = charts.join("infrastructure");
    let org = charts.join("org");
    let version = |chart: &Path| -> anyhow::Result<Value> {
        let mut metadata: Value =
            serde_saphyr::from_slice(&std::fs::read(chart.join("Chart.yaml"))?)?;
        Ok(metadata["version"].take())
    };
    let triple = wamn_registry::Triple::new("acme".parse()?, "prod".parse()?, "billing".parse()?);
    let database =
        wamn_postgres::database::connection_for(&triple, &"abcd1234".parse()?, "acme--prod");
    for (file, count) in [("values-kind.yaml", 1), ("values-gcp.yaml", 2)] {
        let mut values: Value =
            serde_saphyr::from_slice(&std::fs::read(Path::new(PLATFORM_CHART).join(file))?)?;
        let mut entry = json!({
            "chart":infrastructure, "version":version(&infrastructure)?,
            "name":"wamn-infrastructure", "namespace":"platform", "values":values
        });
        let overrides = infrastructure_overrides(&[], &values)?;
        merge_values(&mut entry["values"], overrides);
        let operators = template(
            &entry,
            &[
                "charts/cloudnative-pg/templates/deployment.yaml",
                "charts/plugin-barman-cloud/templates/deployment.yaml",
            ],
        )?;
        let digest = "a".repeat(64);
        values["appChart"] = format!("oci://registry.example/wamn/app@sha256:{digest}").into();
        values["systemSql"]["image"] = format!("registry.example/control@sha256:{digest}").into();
        values["registryEgress"] = json!([{"cidr":"192.0.2.1/32","port":443}]);
        if values["provider"] == "kind" {
            values["podRegistry"] = "registry.local:5000".into();
        } else {
            values["registry"] = "us-central1-docker.pkg.dev/images/platform".into();
        }
        let platform = render_platform_with(values, &["templates/org-provisioning.yaml"])?;
        let inputs = &platform
            .iter()
            .find(|o| o["metadata"]["name"] == "wamn-org-inputs")
            .unwrap()["data"];
        let provider = Provider::from_inputs(inputs)?;
        if provider == Provider::Gcp {
            let gcp: Value = serde_json::from_str(inputs["gcp"].as_str().unwrap())?;
            for (key, value) in entry["values"]["edge"]["gateway"].as_object().unwrap() {
                assert_eq!(gcp[key], *value);
            }
        } else {
            assert!(inputs.get("gcp").is_none());
        }
        let values = org_values(inputs, provider, &database, &triple.org, &[])?;
        let (platform_registry, org_registry) = match provider {
            Provider::Kind => ("registry.local:5000", "registry.local:5000/org-acme"),
            Provider::Gcp => (
                "us-central1-docker.pkg.dev/images/platform",
                "us-central1-docker.pkg.dev/images/org-acme",
            ),
        };
        let configuration = &values["control"]["configuration"];
        assert_eq!(configuration["platform_registry"], platform_registry);
        assert_eq!(configuration["registry"], org_registry);
        assert_eq!(values["registry"], org_registry);
        let objects = template(
            &json!({
                "chart":org, "version":version(&org)?, "name":"wamn-org",
                "namespace":wamn_kubernetes::helm::org_release_namespace(triple.org.as_str()),
                "values":values
            }),
            &["templates/control.yaml", "templates/rbac.yaml"],
        )?;
        let control = objects.iter().find(|o| o["kind"] == "Deployment").unwrap();
        let control_account = &control["spec"]["template"]["spec"]["serviceAccountName"];
        let publisher = objects
            .iter()
            .find(|o| o["kind"] == "ServiceAccount" && o["metadata"]["name"] != *control_account);
        let role = objects.iter().find(|o| o["kind"] == "Role");
        let binding = objects.iter().find(|o| o["kind"] == "RoleBinding");
        if provider == Provider::Gcp {
            let gcp = &entry["values"]["gcp"];
            let project = gcp["projectId"].as_str().unwrap();
            let zone = gcp["zone"].as_str().unwrap();
            let cluster = gcp["clusterName"].as_str().unwrap();
            let identity = &configuration["push_identity"];
            assert_eq!(identity["project"], project);
            assert_eq!(
                identity["cluster_issuer"],
                format!(
                    "https://container.googleapis.com/v1/projects/{project}/locations/{zone}/clusters/{cluster}"
                )
            );
            let publisher = publisher.unwrap();
            let role = role.unwrap();
            let binding = binding.unwrap();
            for object in [publisher, role, binding] {
                assert_eq!(object["metadata"]["namespace"], triple.org.as_str());
            }
            assert_eq!(publisher["automountServiceAccountToken"], false);
            let account = &publisher["metadata"]["name"];
            assert_eq!(
                account,
                &wamn_registry::name::publish_service_account(&triple.org)
            );
            assert_eq!(
                role["rules"],
                json!([{
                    "apiGroups": [""], "resources": ["serviceaccounts/token"],
                    "resourceNames": [account], "verbs": ["create"]
                }])
            );
            assert_eq!(binding["roleRef"]["kind"], "Role");
            assert_eq!(binding["roleRef"]["name"], role["metadata"]["name"]);
            assert_eq!(
                binding["subjects"],
                json!([{
                    "kind": "ServiceAccount", "name": control_account, "namespace": triple.org
                }])
            );
        } else {
            assert!(configuration.get("push_identity").is_none());
            assert!(publisher.is_none() && role.is_none() && binding.is_none());
        }
        let strategy = &control["spec"]["strategy"];
        assert_eq!(strategy["type"], "RollingUpdate");
        assert_eq!(strategy["rollingUpdate"]["maxSurge"], 1);
        assert_eq!(strategy["rollingUpdate"]["maxUnavailable"], 0);
        for deployment in operators.iter().chain([control]) {
            let spec = &deployment["spec"];
            assert_eq!(spec["replicas"], count);
            let affinity = &spec["template"]["spec"]["affinity"]["podAntiAffinity"];
            assert!(affinity["requiredDuringSchedulingIgnoredDuringExecution"].is_null());
            let preferences = affinity["preferredDuringSchedulingIgnoredDuringExecution"]
                .as_array()
                .unwrap();
            assert!(preferences.iter().any(|preference| {
                let term = &preference["podAffinityTerm"];
                term["topologyKey"] == "kubernetes.io/hostname"
                    && term["labelSelector"] == spec["selector"]
            }));
        }
    }
    Ok(())
}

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

#[test]
#[ignore = "requires: bin:helm"]
fn control_reads_the_collector_store_only_when_logs_are_enabled() -> anyhow::Result<()> {
    use serde_json::json;
    use wamn_platform_install::install::{LOGS, LOGS_READER, READER_KEY, logs_values};

    let charts = Path::new(PLATFORM_CHART).parent().unwrap();
    let chart = charts.join("org");
    let metadata: Value = serde_saphyr::from_slice(&std::fs::read(chart.join("Chart.yaml"))?)?;
    let triple = wamn_registry::Triple::new("acme".parse()?, "prod".parse()?, "billing".parse()?);
    let database =
        wamn_postgres::database::connection_for(&triple, &"abcd1234".parse()?, "acme--prod");
    let mut platform: Value =
        serde_saphyr::from_slice(&std::fs::read(charts.join("platform/values-kind.yaml"))?)?;
    let digest = "a".repeat(64);
    platform["appChart"] = format!("oci://registry.example/wamn/app@sha256:{digest}").into();
    platform["systemSql"]["image"] = format!("registry.example/control@sha256:{digest}").into();
    platform["registryEgress"] = json!([{"cidr":"172.18.0.2/32","port":5000}]);
    platform["objectStore"] = json!({
        "addressType":"IPv4", "address":"172.18.0.4", "port":9000,
        "egress":[{"cidr":"172.18.0.4/32","port":9000}]
    });
    for enabled in [true, false] {
        platform["logs"]["enabled"] = enabled.into();
        let logs = logs_values(charts, &platform, &[])?;
        let objects = render_platform_with(platform.clone(), &["templates/org-provisioning.yaml"])?;
        let inputs = &objects
            .iter()
            .find(|o| o["metadata"]["name"] == "wamn-org-inputs")
            .unwrap()["data"];
        let values = org_values(
            inputs,
            Provider::from_inputs(inputs)?,
            &database,
            &triple.org,
            &[],
        )?;
        let boundary = wamn_platform_install::env_install::chart_inputs(
            &triple.org,
            &triple.env,
            inputs,
            &database,
            &[],
        )?;
        let worker = &boundary["workerSettings"];
        assert_eq!(worker["object_store"]["logsEnabled"], enabled);
        assert!(worker.get("log_store").is_none());
        if let Some(logs) = &logs {
            let collector = charts.join("logs");
            let metadata: Value =
                serde_saphyr::from_slice(&std::fs::read(collector.join("Chart.yaml"))?)?;
            let rendered = wamn_test_infrastructure::helm::template(
                &json!({"chart":collector, "version":metadata["version"], "name":LOGS, "namespace":LOGS, "values":logs}),
                &["templates/settings.yaml"],
            )?;
            let store = &rendered
                .iter()
                .find(|o| o["metadata"]["name"] == "wamn-logs-environment")
                .unwrap()["data"];

            assert_eq!(
                values["control"]["configuration"]["log_store"]["region"],
                store["REGION"]
            );
        }
        let objects = wamn_test_infrastructure::helm::template(
            &json!({
                "chart":chart, "version":metadata["version"], "name":"wamn-org",
                "namespace":wamn_kubernetes::helm::org_release_namespace(triple.org.as_str()),
                "values":values
            }),
            &[],
        )?;
        let settings: Value = serde_json::from_str(
            objects
                .iter()
                .find_map(|o| o["data"]["settings.json"].as_str())
                .unwrap(),
        )?;
        let pod = &objects.iter().find(|o| o["kind"] == "Deployment").unwrap()["spec"]["template"]
            ["spec"];
        let volume = pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["secret"]["secretName"] == LOGS_READER);
        let policy = objects
            .iter()
            .find(|o| o["metadata"]["name"] == "allow-control-to-log-store");
        assert!(
            !objects
                .iter()
                .any(|o| o["kind"] == "Secret" && o["metadata"]["name"] == LOGS_READER)
        );
        // Both preflight and installation use org_values before rendering control.
        assert_eq!(
            settings.get("log_store"),
            values["control"]["configuration"].get("log_store")
        );
        let Some(logs) = logs else {
            assert!(settings.get("log_store").is_none());
            assert!(volume.is_none() && policy.is_none());
            continue;
        };
        let store = &settings["log_store"];
        assert_eq!(store["provider"], "s3");
        assert_eq!(store["addressing_style"], "path");
        assert_eq!(store["bucket"], logs["objectStore"]["bucket"]);
        assert_eq!(store["endpoint"], logs["objectStore"]["endpoint"]);
        let volume = volume.unwrap();
        let secret = &volume["secret"];
        assert_eq!(secret["optional"], true);
        assert_eq!(secret["defaultMode"], 0o400);
        let item = &secret["items"][0];
        assert_eq!(item["key"], READER_KEY);
        let mount = pod["containers"][0]["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == volume["name"])
            .unwrap();
        assert_eq!(mount["readOnly"], true);
        assert_eq!(
            store["credential_file"],
            format!(
                "{}/{}",
                mount["mountPath"].as_str().unwrap(),
                item["path"].as_str().unwrap()
            )
        );
        let expected: Vec<_> = logs["egress"]
            .as_array()
            .unwrap()
            .iter()
            .map(|dest| {
                json!({
                    "to": [{"ipBlock": {"cidr":dest["cidr"]}}],
                    "ports": [{"port":dest["port"],"protocol":"TCP"}]
                })
            })
            .collect();
        assert_eq!(policy.unwrap()["spec"]["egress"], Value::Array(expected));
    }
    Ok(())
}
