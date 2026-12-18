//! Check the pod and access rules that Helm assembles across both charts.

use std::collections::BTreeSet;

use anyhow::{Context as _, Result};
use serde_json::json;
use wamn_test_infrastructure::helm::template;

use super::{BUCKET, CHART, CLUSTER, collector_image};

#[test]
#[ignore = "requires: bin:helm"]
fn collector_chart() -> Result<()> {
    let store = json!([{"cidr":"172.18.0.4/32", "port":9000}]);
    let api = json!([{"cidr":"10.96.0.1/32","port":443},{"cidr":"172.18.0.2/32","port":6443}]);
    let version = include_str!("../../../../deploy/charts/logs/Chart.yaml")
        .lines()
        .find_map(|line| line.strip_prefix("version: "))
        .context("chart version")?;
    let objects = template(
        &json!({
            "chart":CHART, "version":version, "name":"wamn-logs", "namespace":"wamn-logs",
            "values":{
                "clusterName":CLUSTER,
                "objectStore":{"bucket":BUCKET,"endpoint":"http://rustfs.platform:9000"},
                "buffer":{"storeDirLimitSize":"64M"}, "egress":store,"apiServer":api
            }
        }),
        &[],
    )?;
    let one = |resource: &str| {
        let mut matches = objects.iter().filter(|o| o["kind"] == resource);
        let object = matches
            .next()
            .unwrap_or_else(|| panic!("missing {resource}"));
        assert!(matches.next().is_none(), "multiple {resource} objects");
        object
    };
    assert!(
        !objects
            .iter()
            .any(|o| matches!(o["kind"].as_str(), Some("Secret" | "Role" | "RoleBinding")))
    );
    let daemon = one("DaemonSet");
    assert_eq!(daemon["metadata"]["namespace"], "wamn-logs");
    let pod = &daemon["spec"]["template"]["spec"];
    let collector = &pod["containers"][0];
    assert_eq!(collector["image"], collector_image());
    let mounts = collector["volumeMounts"].as_array().unwrap();
    let mut expected = std::collections::BTreeMap::from([
        ("/var/log/containers", ("/var/log/containers", true)),
        ("/var/log/pods", ("/var/log/pods", true)),
        ("/var/lib/wamn-logs/tail", ("/tail", false)),
        ("/var/lib/wamn-logs/s3", ("/buffer", false)),
    ]);
    for volume in pod["volumes"].as_array().unwrap() {
        if let Some(path) = volume.get("hostPath") {
            let (target, read_only) = expected
                .remove(path["path"].as_str().unwrap())
                .expect("unexpected host path");
            let mount = mounts.iter().find(|m| m["name"] == volume["name"]).unwrap();
            assert_eq!(mount["mountPath"], target);
            assert_eq!(mount["readOnly"].as_bool().unwrap_or(false), read_only);
            if !read_only {
                assert_eq!(path["type"], "DirectoryOrCreate");
            }
        }
    }
    assert!(expected.is_empty());
    let env = collector["envFrom"].as_array().unwrap();
    assert!(
        env.iter()
            .any(|e| e["secretRef"]["name"] == "wamn-logs-writer")
    );
    let settings = objects
        .iter()
        .find(|o| {
            o["kind"] == "ConfigMap"
                && env
                    .iter()
                    .any(|e| e["configMapRef"]["name"] == o["metadata"]["name"])
        })
        .unwrap();
    let paths: BTreeSet<_> = include_str!("../../../../deploy/charts/logs/files/sources")
        .lines()
        .map(|source| {
            format!(
                "/var/log/containers/{}-*.log",
                source.replace("_*--*_", "_*_")
            )
        })
        .collect();
    assert_eq!(
        settings["data"]["LOG_PATH"]
            .as_str()
            .unwrap()
            .split(',')
            .collect::<BTreeSet<_>>(),
        paths.iter().map(String::as_str).collect()
    );

    let role = one("ClusterRole");
    let binding = one("ClusterRoleBinding");
    assert_eq!(binding["roleRef"]["name"], role["metadata"]["name"]);
    assert_eq!(binding["subjects"][0]["name"], pod["serviceAccountName"]);
    assert_eq!(
        binding["subjects"][0]["namespace"],
        daemon["metadata"]["namespace"]
    );
    let mut permissions = BTreeSet::new();
    for rule in role["rules"].as_array().unwrap() {
        assert_eq!(rule["apiGroups"], json!([""]));
        assert!(rule.get("nonResourceURLs").is_none());
        for resource in rule["resources"].as_array().unwrap() {
            for verb in rule["verbs"].as_array().unwrap() {
                permissions.insert((resource.as_str().unwrap(), verb.as_str().unwrap()));
            }
        }
    }
    assert_eq!(
        permissions,
        ["pods", "namespaces"]
            .into_iter()
            .flat_map(|r| ["get", "list", "watch"].map(|v| (r, v)))
            .collect()
    );

    let policy = &one("NetworkPolicy")["spec"];
    assert_eq!(policy["podSelector"], daemon["spec"]["selector"]);
    assert_eq!(policy["policyTypes"], json!(["Ingress", "Egress"]));
    assert_eq!(policy["ingress"], json!([]));
    let mut destinations = vec![json!({
        "to":[{"namespaceSelector":{"matchLabels":{"kubernetes.io/metadata.name":"kube-system"}},
               "podSelector":{"matchLabels":{"k8s-app":"kube-dns"}}}],
        "ports":[{"port":53,"protocol":"UDP"},{"port":53,"protocol":"TCP"}]
    })];
    for endpoint in store
        .as_array()
        .unwrap()
        .iter()
        .chain(api.as_array().unwrap())
    {
        destinations.push(json!({"to":[{"ipBlock":{"cidr":endpoint["cidr"]}}],
            "ports":[{"port":endpoint["port"],"protocol":"TCP"}]}));
    }
    for rule in policy["egress"].as_array().unwrap() {
        destinations.swap_remove(
            destinations
                .iter()
                .position(|r| r == rule)
                .expect("unexpected egress"),
        );
    }
    assert!(destinations.is_empty());
    Ok(())
}
