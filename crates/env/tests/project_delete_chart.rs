//! Render project upgrades, recovery and deactivation.

use std::{collections::BTreeMap, fs, path::Path};

use serde_json::{Value, json};
use wamn_env::env::{chart_values, lifecycle};
use wamn_kubernetes::deployment_components::{
    BackupStorage, PostgresBackupSettings, PostgresSettings,
};
use wamn_postgres::database::{capture_configuration, connection_for};
use wamn_registry::{Triple, name};

#[test]
#[ignore = "requires: bin:helm"]
fn deletion_renders_only_kept_objects_without_keep() -> anyhow::Result<()> {
    let triple = Triple::new("sample".parse()?, "dev".parse()?, "reports".parse()?);
    let instance = "abcdefgh".parse()?;
    let namespace = name::env_key(&triple.org, &triple.env);
    let owner = connection_for(&triple, &instance, &namespace);
    let cluster = name::project_cluster(&owner.database);
    let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    let image = "example.invalid/wamn-host:test";
    let mut values = database_values(&owner, "10Gi")?;
    chart_values::set_operation_values(
        &mut values,
        &triple,
        &cluster,
        &owner.database,
        std::iter::empty(),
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
    let capture = capture_configuration(owner)?;
    values["cdcReader"] = lifecycle::reader_values(
        &triple,
        &capture,
        image,
        "tls://nats.example.invalid:4222",
        false,
    );
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/charts/project");
    let metadata: Value = serde_saphyr::from_slice(&fs::read(chart.join("Chart.yaml"))?)?;
    let release_namespace = wamn_kubernetes::helm::org_release_namespace(&namespace);
    let mut render = json!({
        "chart": chart, "version": metadata["version"], "name": release,
        "namespace": release_namespace, "values": values,
        "api_versions": ["barmancloud.cnpg.io/v1/ObjectStore"],
    });
    let provisioned = wamn_test_infrastructure::helm::template(&render, &[])?;
    let provisioned_cluster = provisioned
        .iter()
        .find(|object| object["kind"] == "Cluster")
        .expect("the project chart renders a Cluster");
    assert_eq!(
        provisioned_cluster["spec"]["postgresql"]["parameters"],
        render["values"]["cluster"]["parameters"]
    );
    assert!(
        provisioned
            .iter()
            .any(|object| object["kind"] == "Deployment")
    );
    render["values"] = chart_values::delete_values(&namespace, &cluster, &capture.database);

    let objects = wamn_test_infrastructure::helm::template(&render, &[])?;
    assert!(
        objects.is_empty(),
        "deletion must render only existing kept objects"
    );

    let fixture = lookup_chart(&chart)?;
    let mut lookup = BTreeMap::new();
    let mut expected = BTreeMap::new();
    let mut certificates = Vec::new();
    let mut without_keep = None;
    for (index, mut object) in provisioned.into_iter().enumerate() {
        let meta = &mut object["metadata"];
        meta["uid"] = format!("uid-{index}").into();
        meta["resourceVersion"] = "1".into();
        meta["labels"]["app.kubernetes.io/managed-by"] = "Helm".into();
        let annotations = &mut meta["annotations"];
        annotations["meta.helm.sh/release-name"] = release.as_str().into();
        annotations["meta.helm.sh/release-namespace"] = release_namespace.as_str().into();
        let key = object_key(&object);
        if object["kind"] == "Certificate"
            && object["spec"]["isCA"] != true
            && without_keep.is_none()
        {
            object["metadata"]["annotations"]
                .as_object_mut()
                .expect("certificate annotations")
                .remove("helm.sh/resource-policy");
            without_keep = Some(key.clone());
        }
        if object["metadata"]["annotations"]["helm.sh/resource-policy"] == "keep" {
            expected.insert(key.clone(), object["metadata"]["uid"].clone());
        }
        if object["kind"] == "Certificate" {
            certificates.push(object);
        } else {
            lookup.insert(key, object);
        }
    }
    lookup.insert(
        "cert-manager.io/v1/Certificate/".into(),
        json!({"items": certificates}),
    );
    render["render_chart"] = json!(fixture.path());
    render["values"]["fixture"] = json!(lookup);

    let objects = wamn_test_infrastructure::helm::template(&render, &[])?;
    let mut found = BTreeMap::new();
    for mut object in objects {
        assert!(
            object["metadata"]["annotations"]
                .get("helm.sh/resource-policy")
                .is_none()
        );
        let key = object_key(&object);
        let uid = object["metadata"]["uid"].take();
        assert!(found.insert(key, uid).is_none());
    }
    assert!(!found.contains_key(&without_keep.expect("issued certificate in fixture")));
    assert_eq!(found, expected);

    let cluster_key = format!("postgresql.cnpg.io/v1/Cluster/{cluster}");
    render["values"]["fixture"]
        .as_object_mut()
        .expect("lookup fixture")
        .remove(&cluster_key);
    assert!(expected.remove(&cluster_key).is_some());
    let mut found = BTreeMap::new();
    for mut object in wamn_test_infrastructure::helm::template(&render, &[])? {
        let key = object_key(&object);
        assert!(
            found
                .insert(key, object["metadata"]["uid"].take())
                .is_none()
        );
    }
    assert!(
        found
            .keys()
            .any(|key| key.starts_with("barmancloud.cnpg.io/v1/ObjectStore/"))
    );
    assert_eq!(found, expected);
    Ok(())
}

fn object_key(object: &Value) -> String {
    format!(
        "{}/{}/{}",
        object["apiVersion"].as_str().expect("API version"),
        object["kind"].as_str().expect("object type"),
        object["metadata"]["name"].as_str().expect("object name"),
    )
}

fn lookup_chart(chart: &Path) -> anyhow::Result<tempfile::TempDir> {
    let fixture = tempfile::tempdir()?;
    let templates = fixture.path().join("templates");
    fs::create_dir(&templates)?;
    fs::copy(chart.join("Chart.yaml"), fixture.path().join("Chart.yaml"))?;
    fs::copy(
        chart.join("values.yaml"),
        fixture.path().join("values.yaml"),
    )?;
    for entry in fs::read_dir(chart.join("templates"))? {
        let entry = entry?;
        fs::copy(entry.path(), templates.join(entry.file_name()))?;
    }
    fs::write(
        templates.join("_lookup.tpl"),
        r#"{{- define "project.lookup" -}}
            {{- $key := printf "%s/%s/%s" (index . 1) (index . 2) (index . 4) -}}
            {{- get (index . 0).Values.fixture $key | default (dict) | toJson -}}
            {{- end -}}"#,
    )?;

    Ok(fixture)
}

fn database_values(
    owner: &wamn_postgres::database::ConnectionConfig,
    storage: &str,
) -> anyhow::Result<Value> {
    wamn_env::platform_env::database_values(
        owner,
        wamn_env::platform_env::HostCapacity::default(),
        &serde_json::from_value(json!({
            "instances": 1, "cpu": "1", "memory": "1Gi", "storage": storage,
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
    )
}

#[test]
#[ignore = "requires: bin:helm"]
fn small_volume_upgrade_keeps_one_gib_for_replication() -> anyhow::Result<()> {
    let triple = Triple::new("sample".parse()?, "dev".parse()?, "reports".parse()?);
    let namespace = name::env_key(&triple.org, &triple.env);
    let owner = connection_for(&triple, &"abcdefgh".parse()?, &namespace);
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/charts/project");
    let fixture = lookup_chart(&chart)?;
    let metadata: Value = serde_saphyr::from_slice(&fs::read(chart.join("Chart.yaml"))?)?;
    let mut render = json!({
        "chart": fixture.path(), "version": metadata["version"], "name": "reports",
        "namespace": wamn_kubernetes::helm::org_release_namespace(&namespace),
    });
    let key = format!(
        "postgresql.cnpg.io/v1/Cluster/{}",
        name::project_cluster(&owner.database)
    );
    render["values"] = database_values(&owner, "10Gi")?;
    render["values"]["fixture"][&key] =
        json!({"spec":{"postgresql":{"parameters":{"max_slot_wal_keep_size":"1GB"}}}});
    let objects = wamn_test_infrastructure::helm::template(&render, &[])?;
    let upgraded = objects
        .iter()
        .find(|object| object["kind"] == "Cluster")
        .unwrap();
    assert_eq!(
        upgraded["spec"]["postgresql"]["parameters"]["max_slot_wal_keep_size"],
        "1024MB"
    );
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn recovery_requires_the_saved_parameter_map() -> anyhow::Result<()> {
    let triple = Triple::new("sample".parse()?, "dev".parse()?, "reports".parse()?);
    let namespace = name::env_key(&triple.org, &triple.env);
    let owner = connection_for(&triple, &"abcdefgh".parse()?, &namespace);
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/charts/project");
    let metadata: Value = serde_saphyr::from_slice(&fs::read(chart.join("Chart.yaml"))?)?;
    let cluster = database_values(&owner, "10Gi")?["cluster"].take();
    let mut render = json!({
        "chart": chart, "version": metadata["version"], "name": "restore",
        "namespace": wamn_kubernetes::helm::org_release_namespace(&namespace),
        "values": {"namespace":namespace, "cluster":cluster, "recovery":{"targetTime":"2026-11-18T12:00:00Z"}}
    });
    let objects = wamn_test_infrastructure::helm::template(&render, &[])?;
    let restored = objects
        .iter()
        .find(|object| object["kind"] == "Cluster")
        .unwrap();
    assert_eq!(
        restored["spec"]["postgresql"]["parameters"],
        render["values"]["cluster"]["parameters"]
    );
    render["values"]["cluster"]
        .as_object_mut()
        .unwrap()
        .remove("parameters");
    assert!(wamn_test_infrastructure::helm::template(&render, &[]).is_err());
    Ok(())
}
