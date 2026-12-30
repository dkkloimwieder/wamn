//! Submit and run environment and project operation Jobs.

use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wamn_env::env::{
    document::WorkloadRelease,
    worker::{self, Task},
};
use wamn_kubernetes::helm::UpgradeRolledBack;
use wamn_kubernetes::job::{ENV_OPERATION, observe};
use wamn_kubernetes_client::client::KubernetesApi;
use wamn_platform_install::worker_job::worker_job;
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
        let mut api = self.handlers.kubernetes.clone();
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
        self.submit_env_job(project, env, task, command).await
    }

    pub(crate) async fn compute_job(
        &self,
        project: &ProjectId,
        env: &EnvName,
    ) -> anyhow::Result<String> {
        let task = Task::EnvCompute {
            env: env.clone(),
            command_id: uuid::Uuid::new_v4(),
            stop: false,
        };
        let mut result = self.submit_env_job(project, env, &task, None).await?;
        Ok(serde_json::from_value(result["job"].take())?)
    }

    async fn submit_env_job(
        &self,
        project: &ProjectId,
        env: &EnvName,
        task: &Task,
        command: Option<&Command>,
    ) -> anyhow::Result<Value> {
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
            &self.handlers.worker_tracing,
        );
        submit(&api, &mut job, task, command).await
    }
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
pub async fn execute(
    config: &Configuration,
    payload: &str,
    tracing: wamn_platform_install::org::TraceSettings,
) -> anyhow::Result<Value> {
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
    if matches!(task, Task::EnvRefresh { .. } | Task::EnvCompute { .. }) {
        journal = None;
    }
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
        let platform = config.platform(database, &api.namespace, files, tracing)?;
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
        let recorded = async {
            let mut connection =
                wamn_postgres::connect(&config.apply_transaction_database(database)?).await?;
            write_worker_result(
                &mut connection,
                &config.org,
                command,
                result,
                (job_namespace, job_name),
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

pub(crate) async fn write_worker_result(
    connection: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    command: &Command,
    result: &anyhow::Result<Value>,
    job: (&str, &str),
) -> anyhow::Result<()> {
    platform_event::record(connection, org, command, worker_outcome(result), Some(job)).await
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
