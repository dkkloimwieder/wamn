//! The environment worker holds every right that the project chart grants.
//!
//! Kubernetes refuses a Role or RoleBinding from an account that lacks one of its rights.

use std::{collections::BTreeMap, fs, path::Path};

use anyhow::Context as _;
use serde_json::{Value, json};
use wamn_env::env::{chart_values, lifecycle};
use wamn_env::provision_project_env::workload;
use wamn_kubernetes::deployment_components::{
    BackupStorage, PostgresBackupSettings, PostgresSettings,
};
use wamn_platform_install::env_install;
use wamn_postgres::database::{capture_configuration, connection_for};
use wamn_registry::{AppName, Triple, name};
use wamn_test_infrastructure::containers::{PLATFORM_CHART, render_platform_with};

#[test]
#[ignore = "requires: bin:helm"]
fn the_env_worker_holds_every_project_grant() -> anyhow::Result<()> {
    let triple = Triple::new("sample".parse()?, "dev".parse()?, "reports".parse()?);
    let instance = "abcdefgh".parse()?;
    let namespace = name::env_key(&triple.org, &triple.env);
    let owner = connection_for(&triple, &instance, &namespace);

    let mut platform: Value = serde_saphyr::from_slice(&fs::read(
        Path::new(PLATFORM_CHART).join("values-kind.yaml"),
    )?)?;
    platform["registryEgress"] = json!([{"cidr": "172.18.0.2/32", "port": 5000}]);
    platform["appChart"] =
        format!("oci://registry.example/wamn/app@sha256:{}", "a".repeat(64)).into();
    let platform = render_platform_with(platform, &["templates/org-provisioning.yaml"])?;
    let inputs = &platform
        .iter()
        .find(|object| {
            object["kind"] == "ConfigMap" && object["metadata"]["name"] == "wamn-org-inputs"
        })
        .context("the platform renders the org inputs")?["data"];
    let mut boundary = env_install::chart_inputs(&triple.org, &triple.env, inputs, &owner, &[])?;
    let settings = serde_json::from_value(json!({
        "namespace": namespace, "prod": true, "quota": {
            "pods": 20, "jobs": 10, "persistent_volume_claims": 10, "secrets": 100,
            "config_maps": 100, "services": 20, "clusters": 10, "workload_deployments": 20,
            "storage_bytes": 10_i64 << 30, "cpu_millicores": 4000,
            "memory_request_bytes": 4_i64 << 30, "memory_limit_bytes": 8_i64 << 30,
            "default_cpu_millicores": 200, "default_memory_request_bytes": 256 << 20,
            "default_memory_limit_bytes": 1 << 30,
        },
    }))?;
    let login = "wamn_apply_env_0000000000000000000000000000000000000000".parse()?;
    env_install::set_chart_settings(&mut boundary, &settings, &login)?;
    let worker = json!({
        "kind": "ServiceAccount",
        "name": boundary["workerAccount"],
        "namespace": namespace,
    });
    let boundary = render(
        "env-boundary",
        &env_install::boundary_release(&triple.env),
        &wamn_kubernetes::helm::org_release_namespace(triple.org.as_str()),
        &boundary,
    )?;

    let app: AppName = "billing".parse()?;
    let cluster = name::project_cluster(&owner.database);
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    let mut values = wamn_env::platform_env::database_values(
        &owner,
        wamn_env::platform_env::HostCapacity::default(),
        &serde_json::from_value(json!({
            "instances": 1, "cpu": "1", "memory": "1Gi", "storage": "10Gi",
            "backup": {"cadence": "0 0 0 * * *", "retention": "1d"},
        }))?,
        &PostgresSettings {
            image: "example.invalid/postgres:test".into(),
            backup: Some(PostgresBackupSettings {
                bucket: "backups".into(),
                storage: BackupStorage::S3 {
                    endpoint: "https://storage.example.invalid".into(),
                    secret: "backup-login".into(),
                },
            }),
        },
        false,
    )?;
    chart_values::set_operation_values(
        &mut values,
        &triple,
        &cluster,
        &owner.database,
        std::iter::once((&app, &None)),
    )?;
    values["publication"] = chart_values::publication_values(
        &triple,
        &instance,
        &cluster,
        &publication,
        &["public".parse()?],
        &[wamn_package::package_schema::PublicationTable {
            schema: "public".parse()?,
            name: "record".parse()?,
        }],
    )["publication"]
        .take();
    values["databaseConfig"] =
        workload::configuration_values(&triple, &instance, &workload::connections(&owner)?)?;
    values["cdcReader"] = lifecycle::reader_values(
        &triple,
        &capture_configuration(owner)?,
        "example.invalid/wamn-host:test",
        "tls://nats.example.invalid:4222",
        false,
    );
    let project = render(
        "project",
        &name::project_env_resource_name(&triple.org, &triple.project, &triple.env),
        &wamn_kubernetes::helm::org_release_namespace(&namespace),
        &values,
    )?;

    assert!(
        boundary
            .iter()
            .any(|object| object["kind"] == "ServiceAccount"
                && object["metadata"]["namespace"] == namespace
                && object["metadata"]["name"] == name::DATABASE_ACCOUNT)
    );
    for object in boundary.iter().chain(&project) {
        check_database_account(object, name::DATABASE_ACCOUNT);
    }
    let held = held_rules(&boundary, &worker);
    let roles: BTreeMap<_, _> = boundary
        .iter()
        .chain(&project)
        .filter(|object| object["kind"] == "Role")
        .map(|role| (key(role, &role["metadata"]["name"]), role))
        .collect();
    let mut granted: Vec<_> = project
        .iter()
        .filter(|object| object["kind"] == "Role")
        .collect();
    for binding in project
        .iter()
        .filter(|object| object["kind"] == "RoleBinding")
    {
        granted.push(
            roles
                .get(&key(binding, &binding["roleRef"]["name"]))
                .with_context(|| format!("the Role of RoleBinding {}", binding["metadata"]))?,
        );
    }
    for role in granted {
        let namespace = role["metadata"]["namespace"].to_string();
        let held = held.get(&namespace).map_or(&[][..], Vec::as_slice);
        for rule in rules(role) {
            for right in rights(rule) {
                assert!(
                    held.iter().any(|rule| covers(rule, &right)),
                    "{worker} lacks {right:?} in {namespace}, which Role {} grants",
                    role["metadata"]["name"],
                );
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn database_instances_check_only_their_cluster_peers() -> anyhow::Result<()> {
    let triple = Triple::new("sample".parse()?, "dev".parse()?, "reports".parse()?);
    let namespace = name::env_key(&triple.org, &triple.env);
    let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    let owner = connection_for(&triple, &"abcdefgh".parse()?, &namespace);
    let cluster = name::project_cluster(&owner.database);
    let mut values = wamn_env::platform_env::database_values(
        &owner,
        wamn_env::platform_env::HostCapacity::default(),
        &serde_json::from_value(json!({
            "instances": 1, "cpu": "1", "memory": "1Gi", "storage": "10Gi",
        }))?,
        &PostgresSettings {
            image: "example.invalid/postgres:test".into(),
            backup: None,
        },
        false,
    )?;
    chart_values::set_operation_values(
        &mut values,
        &triple,
        &cluster,
        &owner.database,
        std::iter::empty(),
    )?;
    let peer = format!("{release}-allow-project-database-peers");
    let operation = format!("{release}-operation");
    let selector =
        json!({"matchLabels": {"cnpg.io/cluster": cluster, "cnpg.io/podRole": "instance"}});
    let ports = json!([{"port": 8000, "protocol": "TCP"}]);
    let mut baseline = Vec::new();
    for instances in [1, 2] {
        values["cluster"]["instances"] = instances.into();
        let objects = render(
            "project",
            &release,
            &wamn_kubernetes::helm::org_release_namespace(&namespace),
            &values,
        )?;
        let role = objects
            .iter()
            .find(|o| o["kind"] == "Role" && o["metadata"]["name"] == operation)
            .context("project operation Role")?;
        let grants: Vec<_> = rules(role)
            .iter()
            .flat_map(rights)
            .filter(|right| right.name.is_some_and(|name| *name == peer))
            .map(|right| {
                assert_eq!(right.group, "networking.k8s.io");
                assert_eq!(right.resource, "networkpolicies");
                right.verb
            })
            .collect();
        if instances == 1 {
            assert!(grants.is_empty());
        } else {
            assert_eq!(grants, [&json!("get"), &json!("patch")]);
        }
        let mut policies: Vec<_> = objects
            .into_iter()
            .filter(|o| o["kind"] == "NetworkPolicy")
            .collect();
        if instances == 1 {
            assert!(policies.iter().all(|o| o["metadata"]["name"] != peer));
            baseline = policies;
        } else {
            let index = policies
                .iter()
                .position(|o| o["metadata"]["name"] == peer)
                .context("database peer policy")?;
            let policy = policies.remove(index);
            assert_eq!(policies, baseline);
            assert_eq!(
                policy["metadata"],
                json!({"name": peer, "namespace": namespace})
            );
            assert_eq!(
                policy["spec"],
                json!({
                    "podSelector": selector, "policyTypes": ["Ingress", "Egress"],
                    "ingress": [{"from": [{"podSelector": selector}], "ports": ports}],
                    "egress": [{"to": [{"podSelector": selector}], "ports": ports}],
                })
            );
        }
    }
    Ok(())
}

fn check_database_account(object: &Value, account: &str) {
    fn uses_account(value: &Value, account: &str) -> bool {
        match value {
            Value::Array(items) => items.iter().any(|item| uses_account(item, account)),
            Value::Object(fields) => fields.iter().any(|(field, value)| {
                (field == "serviceAccountName" && value == account) || uses_account(value, account)
            }),
            _ => false,
        }
    }
    assert_eq!(uses_account(object, account), object["kind"] == "Cluster");
}

#[test]
#[ignore = "requires: bin:helm"]
fn database_archives_and_egress_follow_the_destination() -> anyhow::Result<()> {
    use wamn_kubernetes::deployment_components::POSTGRES_SETTINGS_KEY;
    use wamn_platform_install::install::infrastructure_overrides;

    let triple = Triple::new("sample".parse()?, "dev".parse()?, "reports".parse()?);
    let namespace = name::env_key(&triple.org, &triple.env);
    let owner = connection_for(&triple, &"abcdefgh".parse()?, &namespace);
    let egress =
        json!([{"cidr":"192.0.2.1/32","port":443},{"cidr":"169.254.169.254/32","port":80}]);
    let gcs = json!({"provider":"gcs","bucketPrefix":"example"});
    let s3 = json!({"provider":"s3","bucketPrefix":"example","endpoint":"https://storage.example.invalid","secret":"backup-login"});
    let store = json!({"egress":egress});
    for (scheme, destination, object_store, expected) in [
        (
            "gs",
            &gcs,
            &Value::Null,
            &wamn_platform_install::org::gcp_api_destinations(),
        ),
        ("gs", &gcs, &store, &egress),
        ("s3", &s3, &store, &egress),
    ] {
        let mut platform: Value = serde_saphyr::from_slice(&fs::read(
            Path::new(PLATFORM_CHART).join("values-kind.yaml"),
        )?)?;
        platform["logs"]["enabled"] = false.into();
        platform["registryEgress"] = json!([{"cidr":"172.18.0.2/32","port":5000}]);
        platform["appChart"] =
            format!("oci://registry.example/wamn/app@sha256:{}", "a".repeat(64)).into();
        platform["postgres"]["backup"] = json!(destination);
        platform["objectStore"] = json!(object_store);
        let mut system = infrastructure_overrides(&[], &platform)?;
        let objects = render_platform_with(platform, &["templates/org-provisioning.yaml"])?;
        let inputs = &objects
            .iter()
            .find(|o| o["metadata"]["name"] == "wamn-org-inputs")
            .unwrap()["data"];
        let boundary = env_install::chart_inputs(&triple.org, &triple.env, inputs, &owner, &[])?;
        let worker_store = boundary["workerSettings"].get("object_store");
        assert!(worker_store.and_then(|s| s.get("origin")).is_none());
        let postgres: PostgresSettings = serde_json::from_str(
            boundary["postgresSettings"][POSTGRES_SETTINGS_KEY]
                .as_str()
                .unwrap(),
        )?;
        let mut project = wamn_env::platform_env::database_values(
            &owner,
            wamn_env::platform_env::HostCapacity::default(),
            &serde_json::from_value(
                json!({"instances":1,"storage":"10Gi","memory":"1Gi","cpu":"1","backup":{}}),
            )?,
            &postgres,
            false,
        )?;
        chart_values::set_operation_values(
            &mut project,
            &triple,
            &name::project_cluster(&owner.database),
            &owner.database,
            std::iter::empty(),
        )?;
        chart_values::set_backup_egress(&mut project, worker_store)?;
        system["postgres"]["backup"] = json!(destination);
        system["objectStore"] = json!(object_store);
        for (chart, ns, field, mut values) in [
            ("project", namespace.as_str(), "cluster", project),
            ("infrastructure", "platform", "systemDatabase", system),
        ] {
            let mut original = String::new();
            for restore in [false, true] {
                let objects = render(chart, "sample", ns, &values)?;
                let resource = |ty: &str| objects.iter().find(|o| o["kind"] == ty).unwrap();
                let cluster = resource("Cluster");
                let spec = &cluster["spec"];
                let name = cluster["metadata"]["name"].as_str().unwrap();
                let storage = resource("ObjectStore");
                let config = &storage["spec"]["configuration"];
                let bucket = name::backup_bucket("example", ns);
                assert_eq!(
                    config["destinationPath"],
                    format!("{scheme}://{bucket}/{name}")
                );
                assert_eq!(
                    config["googleCredentials"]["gkeEnvironment"] == true,
                    scheme == "gs"
                );
                assert_eq!(config["s3Credentials"].is_object(), scheme == "s3");
                let plugin = &spec["plugins"][0];
                assert_eq!(plugin["isWALArchiver"], true);
                assert_eq!(
                    plugin["parameters"]["barmanObjectName"],
                    storage["metadata"]["name"]
                );
                let schedule = &resource("ScheduledBackup")["spec"];
                assert_eq!(schedule["cluster"]["name"], name);
                assert_eq!(schedule["method"], "plugin");
                assert_eq!(schedule["immediate"], true);
                if chart == "project" {
                    let policy = objects
                        .iter()
                        .find(|o| {
                            o["kind"] == "NetworkPolicy"
                                && o["spec"]["egress"][0]["to"][0]["ipBlock"].is_object()
                        })
                        .unwrap();
                    assert_eq!(
                        policy["spec"]["podSelector"]["matchLabels"]["cnpg.io/cluster"],
                        name
                    );
                    let rules: Vec<_> = policy["spec"]["egress"].as_array().unwrap().iter().map(|r| json!({"cidr":r["to"][0]["ipBlock"]["cidr"],"port":r["ports"][0]["port"]})).collect();
                    assert_eq!(&json!(rules), expected);
                } else {
                    let account = "wamn-system-database";
                    for object in &objects {
                        check_database_account(object, account);
                    }
                    assert!(
                        objects
                            .iter()
                            .any(|o| o["kind"] == "ServiceAccount"
                                && o["metadata"]["name"] == account)
                    );
                }
                if restore {
                    assert_eq!(name, original);
                    assert!(spec["bootstrap"]["initdb"].is_null());
                    let database = if chart == "project" {
                        owner.database.as_str()
                    } else {
                        name::SYSTEM_DATABASE
                    };
                    let recovery = &spec["bootstrap"]["recovery"];
                    assert_eq!(recovery["database"], database);
                    assert_eq!(recovery["owner"], database);
                    let source = &spec["externalClusters"][0];
                    assert_eq!(source["name"], recovery["source"]);
                    assert_eq!(
                        recovery["recoveryTarget"]["targetTime"],
                        values[field]["recovery"]["targetTime"]
                    );
                    if chart == "project" {
                        assert_eq!(
                            cluster["metadata"]["annotations"]["wamn.dev/database"],
                            owner.database
                        );
                        assert!(spec["managed"]["roles"].is_array());
                        assert!(spec["certificates"].is_object());
                    }
                    assert_eq!(source["plugin"]["parameters"]["serverName"], original);
                    assert_eq!(
                        source["plugin"]["parameters"]["barmanObjectName"],
                        storage["metadata"]["name"]
                    );
                    assert_eq!(plugin["parameters"]["serverName"], values[field]["archive"]);
                } else {
                    let initdb = &spec["bootstrap"]["initdb"];
                    assert!(initdb.is_object());
                    if chart == "project" {
                        let login =
                            postgres_protocol::escape::escape_identifier(owner.username.as_str());
                        assert!(
                            initdb["postInitSQL"]
                                .as_array()
                                .unwrap()
                                .contains(&values[field]["initializeRoles"])
                        );
                        let grant = format!(
                            "GRANT EXECUTE ON FUNCTION pg_catalog.pg_switch_wal() TO {login};"
                        );
                        assert!(
                            initdb["postInitApplicationSQL"]
                                .as_array()
                                .unwrap()
                                .contains(&json!(grant))
                        );
                    }
                    assert_eq!(plugin["parameters"]["serverName"], name);
                    original = name.to_owned();
                    values[field]["recovery"] =
                        json!({"archive":name,"targetTime":"2026-11-18T12:00:00Z"});
                    assert!(render(chart, "sample", ns, &values).is_err());
                    values[field]["archive"] = format!("{name}-r20261229t195000000000").into();
                }
            }
        }
    }
    Ok(())
}

fn render(
    chart: &str,
    release: &str,
    namespace: &str,
    values: &Value,
) -> anyhow::Result<Vec<Value>> {
    let chart = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/charts")
        .join(chart);
    let metadata: Value = serde_saphyr::from_slice(&fs::read(chart.join("Chart.yaml"))?)?;
    wamn_test_infrastructure::helm::template(
        &json!({
            "chart": chart, "version": metadata["version"], "name": release,
            "namespace": namespace, "values": values,
            "api_versions": ["barmancloud.cnpg.io/v1/ObjectStore"],
        }),
        &[],
    )
}

fn key(object: &Value, name: &Value) -> (String, String) {
    (
        object["metadata"]["namespace"].to_string(),
        name.to_string(),
    )
}

fn rules(role: &Value) -> &[Value] {
    role["rules"].as_array().map_or(&[], Vec::as_slice)
}

/// Collect, by namespace, the rules of each Role that the boundary binds to the account.
fn held_rules<'a>(boundary: &'a [Value], account: &Value) -> BTreeMap<String, Vec<&'a Value>> {
    let mut held = BTreeMap::<_, Vec<_>>::new();
    for binding in boundary.iter().filter(|object| {
        object["kind"] == "RoleBinding"
            && object["subjects"]
                .as_array()
                .is_some_and(|subjects| subjects.contains(account))
    }) {
        let namespace = &binding["metadata"]["namespace"];
        let role = boundary
            .iter()
            .find(|object| {
                object["kind"] == "Role"
                    && object["metadata"]["namespace"] == *namespace
                    && object["metadata"]["name"] == binding["roleRef"]["name"]
            })
            .expect("the boundary renders each Role that it binds");
        held.entry(namespace.to_string())
            .or_default()
            .extend(rules(role));
    }
    held
}

/// One API group, resource, verb and optional object name, as Kubernetes checks a grant.
#[derive(Debug)]
struct Right<'a> {
    group: &'a Value,
    resource: &'a Value,
    verb: &'a Value,
    name: Option<&'a Value>,
}

fn list<'a>(rule: &'a Value, field: &str) -> Vec<&'a Value> {
    rule[field]
        .as_array()
        .map_or_else(Vec::new, |items| items.iter().collect())
}

fn rights(rule: &Value) -> Vec<Right<'_>> {
    let names = list(rule, "resourceNames");
    let names = if names.is_empty() {
        vec![None]
    } else {
        names.into_iter().map(Some).collect()
    };
    let mut rights = Vec::new();
    for group in list(rule, "apiGroups") {
        for resource in list(rule, "resources") {
            for verb in list(rule, "verbs") {
                rights.extend(names.iter().map(|name| Right {
                    group,
                    resource,
                    verb,
                    name: *name,
                }));
            }
        }
    }
    rights
}

fn covers(rule: &Value, right: &Right<'_>) -> bool {
    let has = |field: &str, value: &Value| {
        list(rule, field)
            .into_iter()
            .any(|item| item == value || item == "*")
    };
    let names = list(rule, "resourceNames");
    has("apiGroups", right.group)
        && has("resources", right.resource)
        && has("verbs", right.verb)
        && (names.is_empty() || right.name.is_some_and(|name| names.contains(&name)))
}
