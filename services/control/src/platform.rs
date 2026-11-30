//! Submit and run environment and project operation Jobs.

use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wamn_env::env::{
    document::WorkloadRelease,
    worker::{self, Task},
};
use wamn_kubernetes::helm::UpgradeRolledBack;
use wamn_kubernetes::job::{
    ENV_OPERATION, OPERATION_ANNOTATION, RECOVER_OPERATION, TARGET_ANNOTATION, Worker, observe,
};
use wamn_kubernetes_client::client::KubernetesApi;
use wamn_registry::{EnvName, ProjectId};

use crate::{
    Configuration,
    execution::Execution,
    platform_event::{self, Command, Outcome},
};

impl Execution<'_> {
    async fn env_job_target(
        &self,
        project: &ProjectId,
        env: &EnvName,
    ) -> anyhow::Result<(KubernetesApi, String)> {
        let mut api = self.handlers.operation_jobs.clone();
        api.namespace = self.handlers.logins.namespace(env).await?;
        let org = &self.handlers.org;
        wamn_registry::name::validate_project_env(org, project, env)?;
        let coordinate = wamn_registry::name::project_env_resource_name(org, project, env);
        Ok((api, coordinate))
    }

    pub(crate) async fn env_status(
        &self,
        project: &ProjectId,
        env: &EnvName,
        job: &str,
    ) -> anyhow::Result<Value> {
        let (api, coordinate) = self.env_job_target(project, env).await?;
        observe(&api, job, &coordinate, &[ENV_OPERATION]).await
    }

    pub(crate) async fn operation_job(
        &self,
        task: &Task,
        command: Option<&Command>,
    ) -> anyhow::Result<Value> {
        let Task::Env { project, env, .. } = task else {
            anyhow::bail!("project operations require project route authorization");
        };
        let (api, coordinate) = self.env_job_target(project, env).await?;
        let name = format!("op-{}", uuid::Uuid::new_v4());
        let worker = &self.handlers.worker;
        let mut job = worker_job(
            &name,
            worker,
            &api.namespace,
            &coordinate,
            ENV_OPERATION,
            &worker.service_account,
            self.handlers.registry_token_metadata,
        );
        submit(&api, &mut job, task, command).await
    }
}

pub(crate) fn worker_job(
    name: &str,
    worker: &Worker,
    namespace: &str,
    coordinate: &str,
    operation: &str,
    account: &str,
    registry_token_metadata: bool,
) -> Value {
    let mut job = wamn_kubernetes::job::manifest(
        name,
        &worker.image,
        &["/usr/local/bin/wamn-control"],
        &["worker"],
    );
    job["metadata"]["namespace"] = namespace.into();
    job["metadata"]["annotations"] =
        json!({TARGET_ANNOTATION: coordinate, OPERATION_ANNOTATION: operation});
    job["spec"]["ttlSecondsAfterFinished"] = 3600.into();
    job["spec"]["template"]["spec"]["serviceAccountName"] = account.into();
    job["spec"]["template"]["spec"]["automountServiceAccountToken"] = true.into();
    job["spec"]["template"]["spec"]["volumes"] = json!([
        {"name":"configuration","configMap":{"name":worker.configuration}},
        {"name":"work","emptyDir":{}}
    ]);
    let container = wamn_kubernetes::job::container(&mut job);
    container["volumeMounts"] = json!([
        {"name":"configuration","mountPath":"/etc/wamn/control","readOnly":true},
        {"name":"work","mountPath":"/work"}
    ]);
    if operation != ENV_OPERATION {
        container["resources"]["limits"]["cpu"] = "2".into();
    }
    if matches!(operation, ENV_OPERATION | RECOVER_OPERATION) {
        wamn_kubernetes::worker_mounts::mount_broker_ca(&mut job);
        wamn_kubernetes::worker_mounts::mount_identity_worker_token(
            &mut job,
            std::path::Path::new(wamn_identity_client::TOKEN_PATH),
            wamn_identity_client::TOKEN_AUDIENCE,
        );
    }
    wamn_platform_install::worker_mounts::mount_database_files(&mut job);
    wamn_kubernetes::worker_mounts::mount_registry(&mut job, registry_token_metadata);
    job
}

pub(crate) async fn submit(
    api: &KubernetesApi,
    job: &mut Value,
    task: &impl Serialize,
    command: Option<&Command>,
) -> anyhow::Result<Value> {
    let input = match command {
        Some(command) => json!({
            "task": task,
            "command": command,
            "job_namespace": api.namespace,
            "job_name": job["metadata"]["name"]
        })
        .to_string(),
        None => serde_json::to_string(task)?,
    };
    wamn_kubernetes::job::submit(api, job, &input).await
}

/// Run an authorized lifecycle operation in its Job.
pub async fn execute(config: &Configuration, payload: &str) -> anyhow::Result<Value> {
    #[derive(Deserialize)]
    #[serde(untagged, deny_unknown_fields)]
    enum Request {
        Journaled {
            task: Task,
            command: Command,
            job_namespace: String,
            job_name: String,
        },
        Plain(Task),
    }

    let (task, mut journal) = match serde_json::from_str(payload)? {
        Request::Journaled {
            task,
            command,
            job_namespace,
            job_name,
        } => (task, Some((command, job_namespace, job_name))),
        Request::Plain(task) => (task, None),
    };
    let files = wamn_env::database_files::DatabaseFiles::in_cluster()?;
    let database = config
        .apply_database
        .as_ref()
        .context("worker database configuration is absent")?;
    let api = KubernetesApi::in_cluster()?;
    ensure!(
        database.credentials.namespace == api.namespace
            && database.server_ca.namespace == api.namespace,
        "worker database credentials must belong to its pod namespace"
    );
    files.materialize_system(database).await?;
    let result = async {
        let platform = config.platform(database, &api.namespace, files)?;
        crate::write_kubeconfig(
            std::path::Path::new(crate::WORKER_KUBECONFIG),
            &api.namespace,
        )?;
        worker::execute_task(
            platform,
            &config.org,
            &config.registry,
            &config.platform_registry,
            task,
            async |result, release| {
                record_worker_result(config, database, &mut journal, result, release).await
            },
        )
        .await
    }
    .await;
    record_worker_result(config, database, &mut journal, &result, None).await?;
    result
}

async fn record_worker_result(
    config: &Configuration,
    database: &wamn_postgres::database::ConnectionConfig,
    journal: &mut Option<(Command, String, String)>,
    result: &anyhow::Result<Value>,
    release: Option<WorkloadRelease>,
) -> anyhow::Result<()> {
    if let Some((command, job_namespace, job_name)) = journal.as_mut() {
        if let Some(release) = release {
            command.package_digest = Some(release.package_digest);
            command.helm_revision = i32::try_from(release.revision).ok();
        }
        let outcome = worker_outcome(result);
        let recorded = async {
            let mut connection =
                wamn_postgres::connect(&config.apply_transaction_database(database)?).await?;
            platform_event::record(
                &mut connection,
                &config.org,
                command,
                outcome,
                Some((job_namespace, job_name)),
            )
            .await
        }
        .await;
        let command_id = command.id;
        *journal = None;
        if result.is_ok() {
            recorded?;
        } else if let Err(error) = recorded {
            tracing::error!(%error, %command_id, "record the worker command outcome");
        }
    }
    Ok(())
}

fn worker_outcome(result: &anyhow::Result<Value>) -> Outcome {
    match result {
        Err(error) if error.downcast_ref::<UpgradeRolledBack>().is_some() => Outcome::RolledBack,
        Err(_) => Outcome::Failed("The lifecycle operation Job failed."),
        Ok(_) => Outcome::Succeeded,
    }
}

#[cfg(test)]
#[test]
fn worker_outcome_records_a_restored_upgrade_as_rolled_back() {
    let source = anyhow::anyhow!("upgrade failed");
    let restored = UpgradeRolledBack::new("wamn-helm-example", "shop", source);
    let result = Err(anyhow::Error::new(restored).context("deploy application"));
    assert!(matches!(worker_outcome(&result), Outcome::RolledBack));

    let failed = Err(anyhow::anyhow!("restore failed"));
    assert!(matches!(worker_outcome(&failed), Outcome::Failed(_)));
}
