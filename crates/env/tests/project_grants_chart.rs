//! The environment worker holds every right that the project chart grants.
//!
//! Kubernetes refuses a Role or RoleBinding from an account that lacks one of its rights.

use std::{collections::BTreeMap, fs, path::Path};

use anyhow::Context as _;
use serde_json::{Value, json};
use wamn_env::env::{chart_values, lifecycle};
use wamn_env::provision_project_env::workload;
use wamn_kubernetes::deployment_components::{PostgresBackupSettings, PostgresSettings};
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
                endpoint: "https://storage.example.invalid".into(),
                bucket: "backups".into(),
                secret: "backup-login".into(),
            }),
        },
        false,
    )?;
    chart_values::set_operation_values(
        &mut values,
        &triple,
        &cluster,
        &owner.database,
        std::iter::once(&app),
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
