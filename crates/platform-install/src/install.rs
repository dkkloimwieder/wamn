//! Order infrastructure, shared platform and log collection installation.

use std::{
    net::{IpAddr, SocketAddr},
    path::Path,
};

use anyhow::{Context as _, ensure};
use serde_json::{Value, json};
use tokio::time::Instant;
use wamn_kubernetes::{Target, deployment_components, org_resources};

use crate::org_install::{PLATFORM, api_destinations};
use crate::platform_install::{
    check_infrastructure, install_infrastructure, install_platform, read_values, upgrade,
};

const SYSTEM_CLUSTER: &str = "wamn-pg";

/// The collector release and its namespace.
pub const LOGS: &str = "wamn-logs";
/// The operator-supplied S3 writer Secret.
pub const LOGS_WRITER: &str = "wamn-logs-writer";
/// Operator-supplied S3 reader Secret in each org namespace.
pub const LOGS_READER: &str = "wamn-logs-reader";
/// The JSON key file in the reader Secret.
pub const READER_KEY: &str = "credentials.json";
/// Environment variables read by the S3 output.
pub const WRITER_KEYS: [&str; 2] = ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"];

pub(crate) fn log_endpoint(store: &Value) -> anyhow::Result<String> {
    let address: IpAddr = store["address"]
        .as_str()
        .context("objectStore.address is required for the logs endpoint")?
        .parse()
        .context("objectStore.address must be an IP address for the logs endpoint")?;
    let port = store["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0)
        .context("objectStore.port is required for the logs endpoint")?;
    Ok(format!("http://{}", SocketAddr::new(address, port)))
}

pub(crate) fn resolve_bucket(
    backup: &wamn_kubernetes::deployment_components::PlatformBackup,
    store: &Value,
    namespace: &str,
) -> anyhow::Result<String> {
    ensure!(
        store["egress"].as_array().map_or(
            matches!(backup.storage, deployment_components::BackupStorage::Gcs {}),
            |rules| !rules.is_empty()
        ),
        "postgres.backup requires a nonempty objectStore.egress, or none at all for gcs"
    );
    ensure!(
        !backup.bucket_prefix.is_empty(),
        "postgres.backup requires bucketPrefix"
    );
    let bucket = wamn_registry::name::backup_bucket(&backup.bucket_prefix, namespace);
    ensure!(
        bucket.len() <= 63,
        "PostgreSQL backup bucket exceeds 63 bytes"
    );
    Ok(bucket)
}

/// Resolve infrastructure values for deployment and preflight.
pub fn infrastructure_overrides(api_server: &[Value], inputs: &Value) -> anyhow::Result<Value> {
    let mut values = crate::platform_install::infrastructure_values(api_server, true);
    let backup = &inputs["postgres"]["backup"];
    if !backup.is_null() {
        let backup = serde::Deserialize::deserialize(backup)
            .map_err(|_| anyhow::anyhow!("invalid postgres.backup"))?;
        values["systemDatabase"]["bucket"] =
            resolve_bucket(&backup, &inputs["objectStore"], PLATFORM)?.into();
    }
    Ok(values)
}

/// Resolve the collector inputs for deployment and preflight.
pub fn logs_values(
    charts: &Path,
    values: &Value,
    api_server: &[Value],
) -> anyhow::Result<Option<Value>> {
    let Some(logs) = values.get("logs") else {
        return Ok(None);
    };
    ensure!(logs.is_object(), "logs must be a mapping");
    match logs.get("enabled") {
        None | Some(Value::Bool(false)) => return Ok(None),
        Some(Value::Bool(true)) => {}
        _ => anyhow::bail!("logs.enabled must be a boolean"),
    }
    let defaults = read_values(&charts.join("platform/values.yaml"))?;
    let setting = |key: &str| {
        logs.get(key)
            .unwrap_or(&defaults["logs"][key])
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .with_context(|| format!("logs.{key} is required when logs.enabled is true"))
    };
    let store = &values["objectStore"];
    let egress = store["egress"]
        .as_array()
        .filter(|rules| !rules.is_empty())
        .context("objectStore.egress is required for logs")?;
    Ok(Some(json!({
        "clusterName": setting("clusterName")?,
        "objectStore": {"bucket": setting("bucket")?, "endpoint": log_endpoint(store)?},
        "buffer": {"storeDirLimitSize": setting("storeDirLimitSize")?, "uploadTimeout": setting("uploadTimeout")?},
        "egress": egress,
        "apiServer": api_server,
    })))
}

fn validate_recovery(database: &Value) -> anyhow::Result<()> {
    let recovery = &database["recovery"];
    if recovery.is_null() {
        return Ok(());
    }
    let archive = |value: &Value| {
        value["archive"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    };
    ensure!(
        archive(recovery),
        "systemDatabase.recovery.archive is required"
    );
    ensure!(
        archive(database),
        "systemDatabase.archive is required for recovery"
    );
    ensure!(
        database["archive"] != recovery["archive"],
        "systemDatabase.archive must differ from the recovery source"
    );
    Ok(())
}

fn check_recovery_cluster(database: &Value, cluster: &Value) -> anyhow::Result<()> {
    const BARMAN: &str = "barman-cloud.cloudnative-pg.io";
    let spec = &cluster["spec"];
    let source = &spec["bootstrap"]["recovery"]["source"];
    ensure!(
        source.is_string()
            && spec["externalClusters"].as_array().is_some_and(|clusters| {
                clusters.iter().any(|entry| {
                    let plugin = &entry["plugin"];
                    entry["name"] == *source
                        && plugin["name"] == BARMAN
                        && plugin["parameters"]["serverName"] == database["recovery"]["archive"]
                })
            }),
        "system Cluster recovery source does not match systemDatabase.recovery.archive"
    );
    ensure!(
        spec["plugins"].as_array().is_some_and(|plugins| {
            plugins.iter().any(|plugin| {
                plugin["name"] == BARMAN
                    && plugin["isWALArchiver"] == true
                    && plugin["parameters"]["serverName"] == database["archive"]
            })
        }),
        "system Cluster WAL archive does not match systemDatabase.archive"
    );
    Ok(())
}

/// How to create a missing system Cluster.
#[derive(Debug, Clone, Copy)]
pub enum SystemDatabase {
    New,
    Restore,
}

/// The platform release needs registry egress and includes enabled log collection.
#[derive(Debug)]
pub struct Releases {
    pub infrastructure: bool,
    pub registry_egress: Option<Value>,
}

impl Releases {
    fn needs_system_database(&self) -> bool {
        self.infrastructure || self.registry_egress.is_some()
    }
}

/// Return whether platform SQL can start before the last standby is ready.
fn check_system_database(
    choice: Option<SystemDatabase>,
    releases: &Releases,
    database: &Value,
    cluster: Option<&Value>,
) -> anyhow::Result<bool> {
    if !releases.needs_system_database() {
        return Ok(false);
    }
    let recovery = !database["recovery"].is_null();
    if let Some(cluster) = cluster {
        // Helm can change bootstrap settings, but only a new Cluster restores.
        if recovery {
            check_recovery_cluster(database, cluster)?;
        }
        return Ok(false);
    }
    ensure!(
        releases.infrastructure,
        "--only platform requires system Cluster {PLATFORM}/{SYSTEM_CLUSTER}"
    );
    match choice {
        Some(SystemDatabase::New) => ensure!(
            !recovery,
            "--system-database new conflicts with systemDatabase.recovery"
        ),
        Some(SystemDatabase::Restore) => ensure!(
            recovery,
            "--system-database restore requires systemDatabase.recovery"
        ),
        None => anyhow::bail!(
            "system Cluster {PLATFORM}/{SYSTEM_CLUSTER} is absent. Choose --system-database new or --system-database restore"
        ),
    }
    Ok(database["instances"].as_u64().is_some_and(|n| n >= 3))
}

/// Install the selected releases in dependency order.
/// A new replicated Cluster can finish adding standbys while the platform
/// and logs install. Wait for the full Cluster before returning success.
pub async fn install(
    installer: &Target,
    charts: &Path,
    values: &Path,
    releases: Releases,
    app_chart: &str,
    system_database: Option<SystemDatabase>,
) -> anyhow::Result<()> {
    let inputs = read_values(values)?;
    let database = &inputs["systemDatabase"];
    validate_recovery(database)?;
    let api_server =
        api_destinations(org_resources::api_addresses(installer.client.client()).await?)?;
    let overrides = infrastructure_overrides(&api_server, &inputs)?;
    let logs = logs_values(charts, &inputs, &api_server)?;
    let collector = if let Some(mut overrides) = logs {
        let mut collector = installer.clone();
        collector.namespace = LOGS.into();
        collector.client.namespace = LOGS.into();
        ensure!(
            org_resources::namespace_exists(installer, LOGS).await?,
            "logs require namespace {LOGS}"
        );
        let (present, revision) = collector
            .client
            .secret_key_presence(LOGS_WRITER, &WRITER_KEYS)
            .await
            .with_context(|| format!("logs require Secret {LOGS}/{LOGS_WRITER}"))?;
        ensure!(
            present,
            "Secret {LOGS}/{LOGS_WRITER} requires {}",
            WRITER_KEYS.join(" and ")
        );
        // Restart pods when the bundled config, environment or writer changes.
        let inputs = serde_json::to_vec(&(app_chart, &overrides, revision))?;
        overrides["fluent-bit"]["podAnnotations"]["wamn.dev/logs-revision"] =
            wamn_digest::bytes_sha256(&inputs).to_string().into();
        Some((collector, overrides))
    } else {
        None
    };
    let read_cluster =
        || deployment_components::database_cluster(&installer.client, PLATFORM, SYSTEM_CLUSTER);
    let cluster = if releases.needs_system_database() {
        read_cluster().await?
    } else {
        None
    };
    let overlap = check_system_database(system_database, &releases, database, cluster.as_ref())?;
    if releases.needs_system_database() {
        check_infrastructure(charts, values, &api_server).await?;
        crate::google::Gcloud::default()
            .platform(&inputs, &overrides)
            .await?;
    }
    let platform = releases.registry_egress.is_some();
    let mut database_deadline = None;
    if releases.infrastructure {
        database_deadline =
            install_infrastructure(installer, charts, values, &api_server, &overrides, overlap)
                .await?;
        if let Some(deadline) = database_deadline {
            installer
                .wait_database_primary_and_standby(
                    SYSTEM_CLUSTER,
                    deadline.saturating_duration_since(Instant::now()),
                )
                .await
                .with_context(|| {
                    format!("wait for primary and standby of Cluster {PLATFORM}/{SYSTEM_CLUSTER}")
                })?;
        }
        if platform && !database["recovery"].is_null() {
            // Verify the Cluster created by infrastructure before platform SQL runs.
            let cluster = read_cluster()
                .await?
                .context("system recovery requires a restored system Cluster")?;
            check_recovery_cluster(database, &cluster)?;
        }
    }
    if let Some(registry_egress) = releases.registry_egress {
        let overrides = json!({
            "appChart": app_chart,
            "registryEgress": registry_egress,
            "apiServer": api_server,
        });
        install_platform(installer, charts, values, overrides).await?;
    }
    if (!releases.infrastructure || platform)
        && let Some((collector, overrides)) = collector
    {
        let logs_file = tempfile::NamedTempFile::new()?;
        serde_json::to_writer(logs_file.as_file(), &overrides)?;
        upgrade(&collector, &charts.join("logs"), LOGS, &[logs_file.path()]).await?;
    }
    if let Some(deadline) = database_deadline {
        installer
            .wait_database_cluster(
                SYSTEM_CLUSTER,
                deadline.saturating_duration_since(Instant::now()),
            )
            .await
            .with_context(|| {
                format!("wait for all instances of Cluster {PLATFORM}/{SYSTEM_CLUSTER}")
            })?;
    }
    Ok(())
}

#[test]
fn s3_backup_requires_egress_and_a_bucket_within_the_size_limit() -> anyhow::Result<()> {
    let namespace = "sample--prod";
    let mut backup: wamn_kubernetes::deployment_components::PlatformBackup =
        serde_json::from_value(
            json!({"provider":"s3","bucketPrefix":"a".repeat(63 - namespace.len() - 1),
                "endpoint":"https://storage.example.invalid","secret":"backup-login"}),
        )?;
    for store in [Value::Null, json!({"egress":[]})] {
        assert!(resolve_bucket(&backup, &store, namespace).is_err());
    }
    let store = json!({"egress":[{"cidr":"192.0.2.1/32","port":443}]});
    assert_eq!(resolve_bucket(&backup, &store, namespace)?.len(), 63);
    backup.bucket_prefix.push('a');
    assert!(resolve_bucket(&backup, &store, namespace).is_err());
    Ok(())
}

#[test]
fn missing_system_cluster_requires_a_matching_choice() {
    use SystemDatabase::{New, Restore};

    let recovery = json!({"archive":"next", "recovery":{"archive":"previous"}});
    for registry_egress in [None, Some(json!([]))] {
        let releases = Releases {
            infrastructure: true,
            registry_egress,
        };
        let check =
            |choice, database: &Value| check_system_database(choice, &releases, database, None);
        for database in [json!({}), json!({"recovery":null})] {
            assert!(check(None, &database).is_err());
            assert!(check(Some(Restore), &database).is_err());
            assert!(check(Some(New), &database).is_ok());
        }
        assert!(check(None, &recovery).is_err());
        assert!(check(Some(New), &recovery).is_err());
        assert!(check(Some(Restore), &recovery).is_ok());
    }
}

#[test]
fn only_creating_a_replicated_cluster_allows_an_early_start() -> anyhow::Result<()> {
    let initialized = json!({"spec":{"bootstrap":{"initdb":{}}}});
    let restored = json!({"spec": {
        "bootstrap": {"recovery":{"source":"previous"}},
        "externalClusters": [{"name":"previous", "plugin":{
            "name":"barman-cloud.cloudnative-pg.io", "parameters":{"serverName":"old"}
        }}],
        "plugins": [{"name":"barman-cloud.cloudnative-pg.io", "isWALArchiver":true,
            "parameters":{"serverName":"next"}}]
    }});
    for registry_egress in [None, Some(json!([]))] {
        let releases = Releases {
            infrastructure: true,
            registry_egress,
        };
        for (choice, mut database, existing) in [
            (SystemDatabase::New, json!({}), &initialized),
            (
                SystemDatabase::Restore,
                json!({"archive":"next","recovery":{"archive":"old"}}),
                &restored,
            ),
        ] {
            let check = |database: &Value, cluster: Option<&Value>| {
                check_system_database(Some(choice), &releases, database, cluster)
            };
            database["instances"] = json!(1);
            assert!(!check(&database, None)?);
            assert!(!check(&database, Some(existing))?);
            database["instances"] = json!(3);
            assert!(check(&database, None)?);
            assert!(!check(&database, Some(existing))?);
        }
    }
    Ok(())
}

#[test]
fn first_install_can_be_repeated() -> anyhow::Result<()> {
    use SystemDatabase::{New, Restore};

    let releases = Releases {
        infrastructure: true,
        registry_egress: None,
    };
    let database = json!({});
    let cluster = json!({"spec":{"bootstrap":{"initdb":{}}}});
    let deploy = |choice, observed: Option<&Value>| {
        check_system_database(choice, &releases, &database, observed)
    };
    deploy(Some(New), None)?;
    for choice in [Some(New), Some(Restore), None] {
        deploy(choice, Some(&cluster))?;
    }
    let recovery = json!({"archive":"next", "recovery":{"archive":"previous"}});
    assert!(check_system_database(Some(Restore), &releases, &recovery, Some(&cluster)).is_err());
    Ok(())
}

#[test]
fn only_platform_requires_a_cluster_but_logs_do_not() {
    let platform = Releases {
        infrastructure: false,
        registry_egress: Some(json!([])),
    };
    let logs = Releases {
        infrastructure: false,
        registry_egress: None,
    };
    for database in [
        json!({}),
        json!({"archive":"next", "recovery":{"archive":"previous"}}),
    ] {
        for choice in [
            None,
            Some(SystemDatabase::New),
            Some(SystemDatabase::Restore),
        ] {
            assert!(check_system_database(choice, &platform, &database, None).is_err());
            assert!(check_system_database(choice, &logs, &database, None).is_ok());
        }
    }
}

#[test]
fn recovery_requires_a_distinct_archive() {
    assert!(validate_recovery(&json!({"recovery": null})).is_ok());
    let mut database = json!({"recovery": {"archive": "system"}});
    assert!(validate_recovery(&database).is_err());
    for archive in ["", " ", "system"] {
        database["archive"] = archive.into();
        assert!(validate_recovery(&database).is_err());
    }
    database["archive"] = "system-r2".into();
    assert!(validate_recovery(&database).is_ok());

    let mut cluster = json!({"spec": {
        "bootstrap": {"recovery":{"source":"previous"}},
        "externalClusters": [{"name":"previous", "plugin":{
            "name":"barman-cloud.cloudnative-pg.io", "parameters":{"serverName":"system"}
        }}],
        "plugins": [{"name":"barman-cloud.cloudnative-pg.io", "isWALArchiver":true,
            "parameters":{"serverName":"system-r2"}}]
    }});
    assert!(check_recovery_cluster(&database, &cluster).is_ok());
    database["archive"] = "system-r3".into();
    assert!(check_recovery_cluster(&database, &cluster).is_err());
    database["archive"] = "system-r2".into();
    database["recovery"]["archive"] = "other".into();
    assert!(check_recovery_cluster(&database, &cluster).is_err());
    database["recovery"]["archive"] = "system".into();
    cluster["spec"]["bootstrap"] = json!({"initdb":{}});
    assert!(check_recovery_cluster(&database, &cluster).is_err());
}

#[test]
#[ignore = "requires: bin:helm"]
fn first_infrastructure_pass_checks_the_destination_archive() -> anyhow::Result<()> {
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/charts/infrastructure");
    let metadata = read_values(&chart.join("Chart.yaml"))?;
    let mut entry = json!({
        "chart":chart, "version":metadata["version"], "name":"wamn-infrastructure",
        "namespace":PLATFORM, "values":crate::platform_install::infrastructure_values(&[], false)
    });
    let limit = 63 - "-backup".len();
    let database = &mut entry["values"]["systemDatabase"];
    database["recovery"] = json!({"archive":"Original"});
    database["archive"] = "a".repeat(limit).into();
    let render = |entry: &Value| {
        wamn_test_infrastructure::helm::template(entry, &["templates/network-policies.yaml"])
    };
    render(&entry)?;
    for invalid in ["Capital".to_owned(), "a".repeat(limit + 1)] {
        entry["values"]["systemDatabase"]["archive"] = invalid.into();
        assert!(render(&entry).is_err());
    }
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn system_backup_schedule_follows_the_archive() -> anyhow::Result<()> {
    let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/charts/infrastructure");
    let metadata = read_values(&chart.join("Chart.yaml"))?;
    let mut inputs = json!({
        "postgres":{"backup":{"provider":"gcs", "bucketPrefix":"example"}},
        "objectStore":{"egress":[{"cidr":"192.0.2.1/32","port":443}]}
    });
    let mut values = infrastructure_overrides(&[], &inputs)?;
    values["postgres"] = inputs["postgres"].take();
    values["objectStore"] = inputs["objectStore"].take();
    let mut entry = json!({
        "chart":chart, "version":metadata["version"], "name":"wamn-infrastructure",
        "namespace":PLATFORM, "values":values,
        "api_versions":["barmancloud.cnpg.io/v1/ObjectStore"]
    });
    for archive in [SYSTEM_CLUSTER, "wamn-pg-r2"] {
        let database = &mut entry["values"]["systemDatabase"];
        if archive != SYSTEM_CLUSTER {
            database["archive"] = archive.into();
            database["recovery"] = json!({"archive":SYSTEM_CLUSTER});
        }
        let objects =
            wamn_test_infrastructure::helm::template(&entry, &["templates/system-database.yaml"])?;
        let cluster = objects
            .iter()
            .find(|o| o["kind"] == "Cluster")
            .context("system Cluster")?;
        assert_eq!(cluster["metadata"]["name"], SYSTEM_CLUSTER);
        if archive != SYSTEM_CLUSTER {
            check_recovery_cluster(&entry["values"]["systemDatabase"], cluster)?;
        }
        let schedule = objects
            .iter()
            .find(|o| o["kind"] == "ScheduledBackup")
            .context("system schedule")?;
        assert_eq!(schedule["metadata"]["name"], format!("{archive}-backup"));
        assert!(schedule["metadata"]["annotations"]["helm.sh/resource-policy"].is_null());
    }
    Ok(())
}
