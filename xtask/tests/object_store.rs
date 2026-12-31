//! The platform chart exposes the configured RustFS endpoint to edge.

use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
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

fn named_object<'a>(objects: &'a [Value], resource_type: &str, name: &str) -> &'a Value {
    objects
        .iter()
        .find(|object| object["kind"] == resource_type && object["metadata"]["name"] == name)
        .unwrap_or_else(|| panic!("{resource_type} {name} must render"))
}

fn edge_env(objects: &[Value]) -> &[Value] {
    named_object(objects, "Deployment", "wamn-edge")["spec"]["template"]["spec"]["containers"]
        .as_array()
        .expect("the edge containers render")
        .iter()
        .find(|container| container["name"] == "web")
        .expect("the edge web container renders")["env"]
        .as_array()
        .map_or(&[], Vec::as_slice)
}

fn edge_egress(objects: &[Value]) -> &[Value] {
    named_object(objects, "NetworkPolicy", "allow-edge-egress")["spec"]["egress"]
        .as_array()
        .expect("the edge egress rules render")
}

#[test]
#[ignore = "requires: bin:helm"]
fn edge_policies_follow_the_provider() -> anyhow::Result<()> {
    let render = |provider: &str| -> anyhow::Result<Vec<Value>> {
        let path = Path::new(PLATFORM_CHART).join(format!("values-{provider}.yaml"));
        let mut values: Value = serde_saphyr::from_slice(&std::fs::read(path)?)?;
        values["apiServer"] = json!([{"cidr":"192.0.2.1/32","port":443}]);
        render_platform_with(
            values,
            &[
                "templates/edge-deployment.yaml",
                "templates/edge-network-policy.yaml",
                "templates/edge-egress-policy.yaml",
            ],
        )
    };
    let local = render("kind")?;
    let google = render("gcp")?;
    let local_policy = named_object(&local, "NetworkPolicy", "allow-traefik-to-edge");
    let source = &local_policy["spec"]["ingress"][0]["from"][0];
    assert_eq!(
        source["podSelector"]["matchLabels"]["app.kubernetes.io/name"],
        "traefik"
    );
    let deployment = named_object(&google, "Deployment", "wamn-edge");
    let ports: Vec<_> = deployment["spec"]["template"]["spec"]["containers"][0]["ports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|port| json!({"port":port["containerPort"],"protocol":"TCP"}))
        .collect();
    let ingress = named_object(&google, "NetworkPolicy", "allow-gcp-to-edge");
    assert_eq!(
        ingress["spec"]["ingress"],
        json!([{"from":[
            {"ipBlock":{"cidr":"130.211.0.0/22"}},
            {"ipBlock":{"cidr":"35.191.0.0/16"}}
        ],"ports":ports}])
    );
    let mut additional = vec![json!({
        "to":[{
            "namespaceSelector":{"matchLabels":{"kubernetes.io/metadata.name":"kube-system"}},
            "podSelector":{"matchLabels":{"k8s-app":"node-local-dns"}}
        }],
        "ports":[{"port":53,"protocol":"UDP"},{"port":53,"protocol":"TCP"}]
    })];
    for (cidr, ports) in [
        ("169.254.169.254/32", &[80, 8080][..]),
        ("169.254.169.252/32", &[988, 987]),
        ("199.36.153.4/30", &[443]),
    ] {
        for port in ports {
            additional.push(json!({
                "to":[{"ipBlock":{"cidr":cidr}}],
                "ports":[{"port":port,"protocol":"TCP"}]
            }));
        }
    }
    let expected: HashSet<_> = edge_egress(&local).iter().chain(&additional).collect();
    assert_eq!(
        edge_egress(&google).iter().collect::<HashSet<_>>(),
        expected
    );
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn kind_object_store_renders_the_endpoint_and_edge_access() -> anyhow::Result<()> {
    let mut values: Value = serde_saphyr::from_slice(&std::fs::read(
        Path::new(PLATFORM_CHART).join("values-kind.yaml"),
    )?)?;
    values["objectStore"] = Value::Null;
    let disabled = render_platform_with(values.clone(), &[])?;
    let egress = json!([
        {"cidr": "172.18.0.4/32", "port": 9000},
        {"cidr": "172.18.0.5/32", "port": 9001},
    ]);
    let object_store = json!({
        "addressType": "IPv4",
        "address": "172.18.0.4",
        "port": 9000,
        "egress": egress,
    });
    let expected_egress: Vec<_> = object_store["egress"]
        .as_array()
        .expect("the object store egress fixture is a list")
        .iter()
        .map(|entry| {
            json!({
                "to": [{"ipBlock": {"cidr": entry["cidr"]}}],
                "ports": [{"port": entry["port"], "protocol": "TCP"}],
            })
        })
        .collect();
    values["objectStore"] = object_store;
    let enabled = render_platform_with(values, &[])?;
    let name = "wamn-object-store";
    assert!(
        disabled.iter().all(|object| {
            let metadata = &object["metadata"];
            metadata["name"] != name && metadata["labels"]["kubernetes.io/service-name"] != name
        }),
        "the object store is absent when disabled"
    );
    let service = named_object(&enabled, "Service", name);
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
    let inputs = named_object(&enabled, "ConfigMap", "wamn-org-inputs");
    let store: Value = serde_json::from_str(
        inputs["data"]["objectStore"]
            .as_str()
            .expect("object store inputs"),
    )?;
    let service_name = service["metadata"]["name"].as_str().expect("Service name");
    let namespace = service["metadata"]["namespace"]
        .as_str()
        .expect("Service namespace");
    assert_eq!(
        store["origin"],
        format!(
            "http://{service_name}.{namespace}.svc.cluster.local:{}",
            port["port"]
        ),
    );
    assert_eq!(store["egress"], egress);
    assert_eq!(port["targetPort"], slice["ports"][0]["port"]);
    assert_eq!(port["name"], slice["ports"][0]["name"]);
    assert_eq!(slice["ports"][0]["port"], 9000);
    assert_eq!(slice["addressType"], "IPv4");
    assert_eq!(slice["endpoints"][0]["addresses"][0], "172.18.0.4");
    assert_eq!(secret_names(&enabled), secret_names(&disabled));

    assert_edge_access(&enabled, &disabled, &store["origin"], &expected_egress)
}

fn assert_edge_access(
    enabled: &[Value],
    disabled: &[Value],
    origin: &Value,
    expected_egress: &[Value],
) -> anyhow::Result<()> {
    let edge_config = |objects: &[Value]| -> anyhow::Result<Value> {
        let config = named_object(objects, "ConfigMap", "wamn-edge");
        Ok(serde_json::from_str(
            config["data"]["web.json"].as_str().expect("edge settings"),
        )?)
    };
    assert_eq!(edge_config(enabled)?["bucket"], "s3://wamn-web");
    assert_eq!(edge_config(disabled)?["bucket"], "");

    let enabled_env = edge_env(enabled);
    let disabled_env = edge_env(disabled);
    assert_eq!(
        named_object(enabled, "Deployment", "wamn-edge")["metadata"]["namespace"],
        "hosts"
    );
    for entry in [
        json!({"name": "AWS_ACCESS_KEY_ID", "valueFrom": {"secretKeyRef": {
            "name": "wamn-object-store", "key": "access-key",
        }}}),
        json!({"name": "AWS_SECRET_ACCESS_KEY", "valueFrom": {"secretKeyRef": {
            "name": "wamn-object-store", "key": "secret-key",
        }}}),
        json!({"name": "AWS_ENDPOINT", "value": origin}),
        json!({"name": "AWS_ALLOW_HTTP", "value": "true"}),
    ] {
        assert!(
            enabled_env.contains(&entry),
            "missing edge variable {entry}"
        );
        assert!(
            disabled_env.iter().all(|env| env["name"] != entry["name"]),
            "{} must be absent when disabled",
            entry["name"]
        );
    }

    let disabled_egress = edge_egress(disabled);
    for rule in expected_egress {
        assert!(!disabled_egress.contains(rule), "unexpected rule {rule}");
    }
    let expected_rules: HashSet<_> = disabled_egress.iter().chain(expected_egress).collect();
    let enabled_rules: HashSet<_> = edge_egress(enabled).iter().collect();
    assert_eq!(enabled_rules, expected_rules);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn backup_user_cannot_read_or_write_another_environment_bucket() -> anyhow::Result<()> {
    use wamn_registry::name::env_key;
    use wamn_test_infrastructure::containers::{
        OBJECT_STORE_PORT, create_object_store_account, object_store_admin, start_object_store,
    };

    let org = "local".parse()?;
    let (own, statements) = xtask::backup_access(&env_key(&org, &"east".parse()?));
    let (other, _) = xtask::backup_access(&env_key(&org, &"west".parse()?));
    let (rustfs, _, _) = start_object_store(&own).await?;
    let (account, secret) = create_object_store_account(&rustfs, "backup", statements).await?;
    let check = object_store_admin(
        r#"
        rc bucket create "local/$OTHER"
        request() {
            expected=$1
            bucket=$2
            shift 2
            status=$(printf 'user = "%s:%s"\n' "$ACCOUNT" "$SECRET" |
                curl --config - --aws-sigv4 aws:amz:us-east-1:s3 --silent --output /dev/null \
                    --write-out '%{http_code}' "http://127.0.0.1:$PORT/$bucket/archive" "$@")
            test "$status" = "$expected"
        }
        ACCOUNT=$RUSTFS_ACCESS_KEY SECRET=$RUSTFS_SECRET_KEY request 200 "$OTHER" -X PUT --data backup
        request 200 "$OWN" -X PUT --data backup
        request 200 "$OWN"
        request 403 "$OTHER"
        request 403 "$OTHER" -X PUT --data backup
        "#,
    )
    .with_env_vars([
        ("PORT", OBJECT_STORE_PORT.to_string()),
        ("OWN", own),
        ("OTHER", other),
        ("ACCOUNT", account),
        ("SECRET", secret),
    ]);
    rustfs
        .exec(check)
        .await
        .map_err(|_| anyhow::anyhow!("RustFS backup access check failed"))?;
    Ok(())
}
