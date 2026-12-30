use std::process::Command;
use std::time::Duration;

use super::{
    Cluster, Env, Observed, PLATFORM, cluster::COMMAND_DEADLINE, cluster_support::SYSTEM_CLUSTER,
    postgres_clusters, request::until,
};
use anyhow::{Context as _, ensure};
use k8s_openapi::api::core::v1::{PersistentVolume, PersistentVolumeClaim, Pod};
use kube::{
    Api,
    api::{ApiResource, DeleteParams, DynamicObject, GroupVersionKind, ListParams, LogParams},
};
use serde_json::Value;
use tokio::time::timeout;
use wamn_routes::host_wire::{BackupProblem, EnvStatusResultBackup};

pub(crate) fn platform_values(cluster: &Cluster) -> anyhow::Result<Value> {
    Ok(serde_json::from_reader(std::fs::File::open(
        &cluster.outputs.platform_values_file,
    )?)?)
}

pub(crate) async fn project_store<'a>(
    cluster: &Cluster,
    namespace: &str,
    parameters: &'a Value,
) -> anyhow::Result<(Api<DynamicObject>, &'a str)> {
    let stores = Api::<DynamicObject>::namespaced_with(
        cluster.client.clone(),
        namespace,
        &ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("barmancloud.cnpg.io", "v1", "ObjectStore"),
            "objectstores",
        ),
    );
    let store = parameters["barmanObjectName"]
        .as_str()
        .context("project ObjectStore")?;
    stores.get_metadata(store).await?;
    Ok((stores, store))
}

pub(crate) fn archive_parameters(database: &DynamicObject) -> anyhow::Result<&Value> {
    database.data["spec"]["plugins"]
        .as_array()
        .and_then(|plugins| {
            plugins
                .iter()
                .find(|plugin| plugin["isWALArchiver"] == true)
        })
        .map(|plugin| &plugin["parameters"])
        .context("WAL archive parameters")
}

pub(crate) async fn refused_output(command: Command) -> anyhow::Result<Vec<u8>> {
    let output = timeout(
        COMMAND_DEADLINE,
        tokio::process::Command::from(command)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    ensure!(
        matches!(output.status.code(), Some(code) if code != 0),
        "expected command refusal"
    );
    Ok(output.stdout)
}

pub(crate) enum Database<'a> {
    System(&'a Cluster),
    Project(&'a Env, &'a str),
}

pub(crate) async fn wait_backup(database: Database<'_>) -> anyhow::Result<()> {
    let (cluster, namespace, name, env) = match database {
        Database::System(cluster) => (cluster, PLATFORM.to_owned(), SYSTEM_CLUSTER, None),
        Database::Project(env, name) => (&env.org.cluster, env.namespace(), name, Some(env)),
    };
    until(
        COMMAND_DEADLINE,
        "successful base backup and continuous archiving",
        async || {
            let command = if let Some(env) = env {
                let mut command = env.org.command().await?;
                command.args(["status", "--env"]).arg(&env.file);
                command
            } else {
                let mut command = cluster.command();
                command.args(["platform", "status"]);
                command
            };
            let output = timeout(
                Duration::from_secs(60),
                tokio::process::Command::from(command)
                    .kill_on_drop(true)
                    .output(),
            )
            .await??;
            let mut result: Value = serde_json::from_slice(&output.stdout)?;
            let status = if env.is_none() {
                &mut result
            } else {
                &mut result[0]["status"]
            };
            let backup: EnvStatusResultBackup = serde_json::from_value(status["backup"].take())?;
            if matches!(backup.problem, Some(BackupProblem::ArchivingFailed)) {
                check_archive(cluster, &namespace, name).await?;
            }
            Ok((output.status.success()
                && backup.enabled
                && backup.archiving == Some(true)
                && backup.last_success.is_some_and(|time| !time.is_empty())
                && backup.problem.is_none())
            .then_some(()))
        },
    )
    .await
}

fn database_selector(name: &str) -> ListParams {
    ListParams::default().labels(&format!("cnpg.io/cluster={name}"))
}

async fn check_archive(cluster: &Cluster, namespace: &str, name: &str) -> anyhow::Result<()> {
    let pods = Api::<Pod>::namespaced(cluster.client.clone(), namespace);
    let params = LogParams {
        container: Some("plugin-barman-cloud".into()),
        ..Default::default()
    };
    // A pod or its sidecar can be unavailable while archiving recovers.
    let Ok(list) = pods.list_metadata(&database_selector(name)).await else {
        return Ok(());
    };
    for pod in list {
        let Some(pod) = pod.metadata.name else {
            continue;
        };
        let Ok(log) = pods.logs(&pod, &params).await else {
            continue;
        };
        for line in log.lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["logger"] == "barman-cloud-check-wal-archive"
                && event["msg"]
                    .as_str()
                    .is_some_and(|msg| msg.contains("Expected empty archive"))
            {
                anyhow::bail!(
                    "cannot archive WAL for {namespace}/{name}: the destination must be empty"
                );
            }
        }
    }
    Ok(())
}

pub(crate) async fn wait_archived(mut database: Observed) -> anyhow::Result<()> {
    // A later segment also covers this write. Exclude history and backup files.
    let segment: String = sqlx::query_scalar("SELECT pg_walfile_name(pg_current_wal_insert_lsn())")
        .fetch_one(&mut database.connection)
        .await?;
    until(COMMAND_DEADLINE, "archive the committed writes", async || {
        let archived: bool = sqlx::query_scalar(
            r#"SELECT COALESCE(length(last_archived_wal) = 24 AND last_archived_wal COLLATE "C" >= $1, false)
               FROM pg_stat_archiver"#,
        ).bind(&segment).fetch_one(&mut database.connection).await?;
        Ok(archived.then_some(()))
    }).await
}

pub(crate) async fn lose_database(
    cluster: &Cluster,
    namespace: &str,
    name: &str,
) -> anyhow::Result<()> {
    let databases = postgres_clusters(&cluster.client, namespace);
    let pods = Api::<Pod>::namespaced(cluster.client.clone(), namespace);
    let claims = Api::<PersistentVolumeClaim>::namespaced(cluster.client.clone(), namespace);
    let volumes = Api::<PersistentVolume>::all(cluster.client.clone());
    let selector = database_selector(name);
    // Pooler pods have the Cluster label, but they belong to their Pooler and stay.
    let database_pods =
        ListParams::default().labels(&format!("cnpg.io/cluster={name},cnpg.io/podRole!=pooler"));
    let bound = claims
        .list(&selector)
        .await?
        .items
        .into_iter()
        .map(|claim| {
            claim
                .spec
                .and_then(|spec| spec.volume_name)
                .context("unbound database claim")
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    ensure!(
        !bound.is_empty(),
        "no database volumes for {namespace}/{name}"
    );
    databases.delete(name, &DeleteParams::foreground()).await?;
    until(
        COMMAND_DEADLINE,
        "database, pod, claim and volume deletion",
        async || {
            if databases.get_metadata_opt(name).await?.is_some()
                || !pods.list_metadata(&database_pods).await?.items.is_empty()
                || !claims.list_metadata(&selector).await?.items.is_empty()
            {
                return Ok(None);
            }
            for volume in &bound {
                if volumes.get_metadata_opt(volume).await?.is_some() {
                    return Ok(None);
                }
            }
            Ok(Some(()))
        },
    )
    .await
}
