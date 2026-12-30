//! Runtime status, database backups, and optional counts.

use std::{collections::BTreeMap, time::Duration};

use anyhow::Context as _;
use chrono::DateTime;
use serde_json::Value;
use wamn_kubernetes::deployment_components::{backup_store, database_cluster};
use wamn_kubernetes_client::client::KubernetesApi;
use wamn_registry::{EnvName, OrgId, ProjectId, Triple, name};
use wamn_routes::host_wire::{
    BackupProblem, EnvStatusResult, EnvStatusResultBackup, EnvStatusResultRollout,
    EnvStatusResultWorkload, EnvStatusResultWorkloadCondition,
};

use crate::env::document::release_annotations;

/// Counts reported for the shared host rollout.
#[derive(Debug, Default)]
pub struct HostRollout {
    pub replicas: Option<i32>,
    pub updated_replicas: Option<i32>,
    pub ready_replicas: Option<i32>,
    pub available_replicas: Option<i32>,
}

/// A candidate deployment and the metadata that identifies its environment.
#[derive(Debug)]
pub struct HostDeployment<'a> {
    pub name: Option<&'a str>,
    pub env: Option<&'a str>,
    pub rollout: HostRollout,
}

/// A deployed workload's metadata and JSON fields.
#[derive(Debug)]
pub struct Workload<'a> {
    pub name: Option<&'a str>,
    pub annotations: Option<&'a BTreeMap<String, String>>,
    pub data: &'a Value,
}

impl Workload<'_> {
    fn annotation(&self, key: &str) -> Option<&str> {
        self.annotations?.get(key).map(String::as_str)
    }
}

/// Select workloads for one project environment by the host status annotation.
pub fn project_workloads<'a>(
    org: &OrgId,
    project: &ProjectId,
    env: &EnvName,
    workloads: impl IntoIterator<Item = Workload<'a>>,
) -> impl Iterator<Item = Workload<'a>> {
    let coordinate = name::host_status(org, project, env);
    workloads
        .into_iter()
        .filter(move |workload| workload.annotation("wamn.env") == Some(coordinate.as_str()))
}

/// Report the shared host rollout and workloads for one project environment.
///
/// # Errors
/// Returns an error if a matching workload lacks valid release metadata.
pub fn runtime_status<'a>(
    org: &OrgId,
    project: &ProjectId,
    env: &EnvName,
    deployments: impl IntoIterator<Item = HostDeployment<'a>>,
    workloads: impl IntoIterator<Item = Workload<'a>>,
) -> anyhow::Result<EnvStatusResult> {
    let env_coordinate = format!("{org}/{env}");
    let group = name::env_host_name(org, env);
    let deployment_name = name::host_deployment_name(&group);
    let rollout = deployments
        .into_iter()
        .find(|deployment| {
            deployment.name == Some(deployment_name.as_str())
                && deployment.env == Some(env_coordinate.as_str())
        })
        .map_or_else(HostRollout::default, |deployment| deployment.rollout);
    let workloads = project_workloads(org, project, env, workloads)
        .map(|workload| {
            let name = workload.name.context("workload has no name")?;
            let release = release_annotations(workload.annotations)?;
            let conditions = workload.data["status"]["conditions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| {
                    Some(EnvStatusResultWorkloadCondition {
                        r#type: row["type"].as_str()?.to_owned(),
                        status: row["status"].as_str()?.to_owned(),
                    })
                })
                .collect::<Vec<_>>();
            Ok(EnvStatusResultWorkload {
                name: name.to_owned(),
                app: workload.annotation("wamn.app").map(str::to_owned),
                package_digest: release.package_digest.to_string(),
                revision: release.revision,
                conditions,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(EnvStatusResult {
        backup: EnvStatusResultBackup::default(),
        rollout: EnvStatusResultRollout {
            replicas: rollout.replicas.unwrap_or(0),
            updated_replicas: rollout.updated_replicas.unwrap_or(0),
            ready_replicas: rollout.ready_replicas.unwrap_or(0),
            available_replicas: rollout.available_replicas.unwrap_or(0),
        },
        workloads,
        users_with_role: None,
        roles: None,
        memberships: None,
    })
}

/// Bound optional reads so an unavailable service cannot prevent a status answer.
const STATUS_TIMEOUT: Duration = Duration::from_secs(2);

/// The database and active backup archive recorded for a project.
#[derive(Debug)]
pub struct ProjectBackup {
    cluster: String,
    archive: Option<String>,
}

/// Read the settings in the same transaction that checks the project.
pub async fn project_backup(
    connection: &mut sqlx::PgConnection,
    triple: &Triple,
) -> anyhow::Result<Option<ProjectBackup>> {
    let Some((instance, applied)) =
        crate::registry::configuration::read_applied(connection, triple).await?
    else {
        return Ok(None);
    };
    let database =
        name::project_env_database_name(&triple.org, &triple.project, &triple.env, &instance);
    Ok(Some(ProjectBackup {
        cluster: name::project_cluster(&database),
        archive: applied
            .database
            .backup
            .filter(|backup| backup.enabled)
            .map(|_| applied.archive),
    }))
}

enum Archive<'a> {
    Project(Option<&'a str>),
    System,
}

/// Report the applied backup settings and the current database state.
pub async fn project_backup_status(
    api: &KubernetesApi,
    namespace: &str,
    saved: Option<ProjectBackup>,
) -> EnvStatusResultBackup {
    let Some(saved) = saved else {
        return EnvStatusResultBackup::default();
    };
    backup_status(
        api,
        namespace,
        &saved.cluster,
        Archive::Project(saved.archive.as_deref()),
    )
    .await
}

/// Use the system Cluster to identify the active archive.
pub async fn system_backup_status(target: &wamn_kubernetes::Target) -> EnvStatusResultBackup {
    backup_status(
        &target.client,
        &target.namespace,
        "wamn-pg",
        Archive::System,
    )
    .await
}

async fn backup_status(
    api: &KubernetesApi,
    namespace: &str,
    name: &str,
    source: Archive<'_>,
) -> EnvStatusResultBackup {
    observe_backup(
        source,
        database_cluster(api, namespace, name),
        backup_store(api, namespace, name),
    )
    .await
}

async fn observe_backup<E>(
    source: Archive<'_>,
    cluster: impl Future<Output = Result<Option<Value>, E>>,
    store: impl Future<Output = Result<Value, E>>,
) -> EnvStatusResultBackup {
    let deadline = tokio::time::Instant::now() + STATUS_TIMEOUT;
    let mut status = EnvStatusResultBackup {
        enabled: matches!(source, Archive::Project(Some(_))),
        ..Default::default()
    };
    let cluster = match tokio::time::timeout_at(deadline, cluster).await {
        Ok(Ok(Some(cluster))) => cluster,
        Ok(Ok(None)) => {
            status.problem = Some(BackupProblem::ClusterMissing);
            return status;
        }
        Ok(Err(_)) | Err(_) => {
            status.problem = Some(BackupProblem::ReadFailed);
            return status;
        }
    };
    let archive = match source {
        Archive::Project(archive) => archive,
        Archive::System => cluster["spec"]["plugins"].as_array().and_then(|plugins| {
            plugins
                .iter()
                .find(|plugin| plugin["name"] == "barman-cloud.cloudnative-pg.io")
                .and_then(|plugin| plugin["parameters"]["serverName"].as_str())
        }),
    };
    let Some(archive) = archive else {
        return status;
    };
    status.enabled = true;
    status.archiving = cluster["status"]["conditions"]
        .as_array()
        .and_then(|conditions| {
            conditions
                .iter()
                .find(|row| row["type"] == "ContinuousArchiving")
        })
        .and_then(|row| match row["status"].as_str()? {
            "True" => Some(true),
            "False" => Some(false),
            _ => None,
        });
    let store = tokio::time::timeout_at(deadline, store)
        .await
        .ok()
        .and_then(Result::ok);
    let window = store
        .as_ref()
        .map(|store| &store["status"]["serverRecoveryWindow"][archive]);
    let time = |field: &str| DateTime::parse_from_rfc3339(window?[field].as_str()?).ok();
    let success = time("lastSuccessfulBackupTime");
    let failure = time("lastFailedBackupTime");
    status.last_success =
        success.map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true));
    status.problem = if status.archiving == Some(false) {
        Some(BackupProblem::ArchivingFailed)
    } else if store.is_none() {
        Some(BackupProblem::ReadFailed)
    } else if failure > success {
        Some(BackupProblem::BackupFailed)
    } else {
        None
    };
    status
}

async fn optional_status_count<T>(
    project: &ProjectId,
    env: &EnvName,
    source: &str,
    read: impl Future<Output = anyhow::Result<T>>,
) -> Option<T> {
    match tokio::time::timeout(STATUS_TIMEOUT, read).await {
        Ok(Ok(value)) => Some(value),
        Ok(Err(error)) => {
            tracing::warn!(%error, %project, %env, source, "environment status count read failed");
            None
        }
        Err(_) => {
            tracing::warn!(
                %project,
                %env,
                source,
                "environment status count read timed out"
            );
            None
        }
    }
}

/// Add independent count results to runtime status, using null for unavailable counts.
pub async fn status_with_counts(
    mut status: EnvStatusResult,
    project: &ProjectId,
    env: &EnvName,
    app: impl Future<Output = anyhow::Result<(i32, i32)>>,
    memberships: impl Future<Output = anyhow::Result<i32>>,
) -> EnvStatusResult {
    let (app, memberships) = tokio::join!(
        optional_status_count(project, env, "app", app),
        optional_status_count(project, env, "memberships", memberships),
    );
    status.users_with_role = app.map(|counts| counts.0);
    status.roles = app.map(|counts| counts.1);
    status.memberships = memberships;
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::future::{pending, ready};

    fn sample_status() -> EnvStatusResult {
        EnvStatusResult {
            backup: EnvStatusResultBackup::default(),
            rollout: EnvStatusResultRollout {
                replicas: 1,
                updated_replicas: 1,
                ready_replicas: 1,
                available_replicas: 1,
            },
            workloads: Vec::new(),
            users_with_role: None,
            roles: None,
            memberships: None,
        }
    }

    const SYSTEM_ARCHIVE: &str = "db-r20261130t195000000000";

    fn cluster(state: &str) -> impl Future<Output = Result<Option<Value>, ()>> {
        ready(Ok(Some(json!({
            "spec": {"plugins": [{
                "name": "barman-cloud.cloudnative-pg.io", "parameters": {"serverName": SYSTEM_ARCHIVE}
            }]},
            "status": {"conditions": [{"type": "ContinuousArchiving", "status": state}]}
        }))))
    }

    #[tokio::test]
    async fn system_backup_uses_the_current_plugin_archive() {
        let store = json!({"status":{"serverRecoveryWindow":{
            "db":{"lastSuccessfulBackupTime":"2026-11-01T00:00:00Z"},
            (SYSTEM_ARCHIVE):{"lastSuccessfulBackupTime":"2026-12-01T02:00:00Z",
                     "lastFailedBackupTime":"2026-12-01T01:00:00Z"}
        }}});
        let backup = observe_backup(Archive::System, cluster("True"), ready(Ok(store))).await;
        assert!(backup.enabled);
        assert_eq!(backup.archiving, Some(true));
        assert_eq!(backup.last_success.as_deref(), Some("2026-12-01T02:00:00Z"));
        assert!(backup.problem.is_none());
    }

    #[tokio::test]
    async fn env_status_reports_wal_failure_even_when_store_read_fails() {
        let mut status = sample_status();
        status.backup = observe_backup(
            Archive::Project(Some("db")),
            cluster("False"),
            ready(Err(())),
        )
        .await;
        let answer = wamn_routes::host_operations::ENV_STATUS
            .answer(status)
            .unwrap();
        assert_eq!(
            answer["backup"],
            json!({
                "enabled": true, "archiving": false, "last_success": null, "problem": "archiving_failed"
            })
        );
    }

    #[tokio::test]
    async fn project_uses_saved_archive_and_compares_backup_instants() {
        let store = json!({"status":{"serverRecoveryWindow":{
            "db":{"lastSuccessfulBackupTime":"2026-12-01T02:00:00Z",
                  "lastFailedBackupTime":"2026-12-01T01:30:00-01:00"}
        }}});
        let backup = observe_backup(
            Archive::Project(Some("db")),
            cluster("True"),
            ready(Ok(store)),
        )
        .await;
        assert!(matches!(backup.problem, Some(BackupProblem::BackupFailed)));
        assert_eq!(backup.last_success.as_deref(), Some("2026-12-01T02:00:00Z"));
    }

    #[tokio::test]
    async fn new_archive_has_no_success_or_problem() {
        let backup = observe_backup(
            Archive::Project(Some("db")),
            cluster("Unknown"),
            ready(Ok(json!({}))),
        )
        .await;
        assert!(backup.enabled);
        assert!(backup.last_success.is_none());
        assert!(backup.archiving.is_none());
        assert!(backup.problem.is_none());
    }

    #[tokio::test]
    async fn disabled_backup_ignores_archive_state() {
        let backup = observe_backup(Archive::Project(None), cluster("False"), ready(Err(()))).await;
        assert!(!backup.enabled);
        assert!(backup.archiving.is_none());
        assert!(backup.problem.is_none());
    }

    #[tokio::test]
    async fn saved_database_requires_a_cluster_even_when_backups_are_off() {
        let backup = observe_backup(Archive::Project(None), ready(Ok(None)), ready(Err(()))).await;
        assert!(matches!(
            backup.problem,
            Some(BackupProblem::ClusterMissing)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn backup_read_failure_and_timeout_keep_the_saved_setting() {
        let source = || Archive::Project(Some("db"));
        let failed = observe_backup(source(), ready(Err(())), pending()).await;
        let timed_out = observe_backup(source(), cluster("True"), pending()).await;
        assert_eq!(timed_out.archiving, Some(true));
        for backup in [failed, timed_out] {
            assert!(backup.enabled);
            assert!(matches!(backup.problem, Some(BackupProblem::ReadFailed)));
        }
    }

    #[tokio::test]
    async fn status_answers_when_count_reads_fail() {
        let status = sample_status();
        let expected = serde_json::to_value(&status).unwrap();
        let answer = status_with_counts(
            status,
            &"billing".parse().unwrap(),
            &"dev".parse().unwrap(),
            async { anyhow::bail!("application unavailable") },
            async { anyhow::bail!("control unavailable") },
        )
        .await;
        assert_eq!(serde_json::to_value(answer).unwrap(), expected);
    }

    #[tokio::test]
    async fn status_answers_when_count_reads_time_out() {
        let status = sample_status();
        let expected = serde_json::to_value(&status).unwrap();
        let answer = status_with_counts(
            status,
            &"billing".parse().unwrap(),
            &"dev".parse().unwrap(),
            std::future::pending(),
            std::future::pending(),
        )
        .await;
        assert_eq!(serde_json::to_value(answer).unwrap(), expected);
    }
}
