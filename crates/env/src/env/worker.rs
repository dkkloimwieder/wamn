//! Check environment and project activity under the lock before project operations.

use super::{
    Platform, capture_gap,
    database::DatabaseConnection,
    document::{EnvDocument, EnvFile, WorkloadRelease},
    operation, refresh,
    runtime::resolve_platform,
};
use crate::registry::lifecycle_lock::LifecycleLock;
use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};
use wamn_registry::{EnvName, OrgId, Triple};

pub const INACTIVE_ENV: &str = "The environment is inactive. Activate it first.";

async fn require_active_env(
    lock: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
) -> anyhow::Result<()> {
    ensure!(
        crate::env_sql_effects::env_active(lock, org, env).await?,
        INACTIVE_ENV
    );
    Ok(())
}

pub(super) async fn require_active_operation(
    lock: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<()> {
    require_active_env(lock, &triple.org, &triple.env).await?;
    crate::env_registry::require_active_project(&mut *lock.client().await, triple).await
}

// Leave time to record the outcome and return it before Kubernetes stops the Job.
pub(super) const ENV_RESULT_TIME: Duration = Duration::from_secs(30);

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub project: wamn_registry::ProjectId,
    pub env: wamn_registry::EnvName,
    #[serde(default)]
    pub app: Option<wamn_registry::AppName>,
    #[serde(default)]
    pub release: Option<wamn_digest::Digest>,
    #[serde(default)]
    pub job: Option<String>,
    pub revision: Option<std::num::NonZeroU32>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Deploy,
    Rollback,
    Stop,
    Diff,
    Apply,
    Reset,
    Recover,
    Close,
}

impl Operation {
    /// The project operation commands supported by workers.
    pub const ALL: [Self; 8] = [
        Self::Deploy,
        Self::Rollback,
        Self::Stop,
        Self::Diff,
        Self::Apply,
        Self::Reset,
        Self::Recover,
        Self::Close,
    ];

    pub fn command(self) -> &'static str {
        match self {
            Self::Deploy => "deploy",
            Self::Rollback => "rollback",
            Self::Stop => "stop",
            Self::Diff => "diff",
            Self::Apply => "apply",
            Self::Reset => "reset",
            Self::Recover => wamn_kubernetes::job::RECOVER_OPERATION,
            Self::Close => "close",
        }
    }
}

/// Execute a project operation using the org and platform artifact origins.
async fn execute(
    org: &OrgId,
    org_origin: &str,
    platform_origin: &str,
    platform: &mut Platform,
    (operation, request): (Operation, Request),
    mut complete: impl AsyncFnMut(&anyhow::Result<Value>, Option<WorkloadRelease>) -> anyhow::Result<()>,
) -> anyhow::Result<Value> {
    let Request {
        env,
        project,
        app,
        release: digest,
        revision,
        ..
    } = request;
    let triple = Triple::new(org.clone(), env, project);
    let database = platform.system_database_url.clone();
    Box::pin(LifecycleLock::hold(
        DatabaseConnection::Direct(&database),
        &triple,
        async |system| {
            let mut release = None;
            let result = async {
                require_active_operation(system, &triple).await?;
                super::restore::check_operation(platform, system, &triple, operation).await?;
                if matches!(
                    operation,
                    Operation::Deploy | Operation::Apply | Operation::Reset | Operation::Recover | Operation::Close
                ) {
                    resolve_platform(platform).await?;
                }
                match operation {
                    Operation::Recover => {
                        let recovered = capture_gap::recover(platform, system, &triple).await?;
                        Ok(
                            json!({"slot":recovered.replication_name,"reason":recovered.reason,"start_lsn":recovered.start_lsn,
                        "start_at":recovered.start_at.to_rfc3339(),"end_lsn":recovered.end_lsn,
                        "created_at":recovered.created_at.to_rfc3339()}),
                        )
                    }
                    Operation::Close => {
                        let closed = capture_gap::close(platform, system, &triple).await?;
                        Ok(
                            json!({"slot":closed.replication_name,"created_at":closed.created_at.to_rfc3339(),
                        "resync_at":closed.resync_at.to_rfc3339()}),
                        )
                    }
                    Operation::Reset => {
                        EnvDocument::read(system, &triple).await?;
                        operation::reset(platform, system, &triple).await
                    }
                    _ => {
                        let app = app.context("application is required")?;
                        let document = EnvDocument::read(system, &triple).await?;
                        let integration_base;
                        let component_base;
                        operation::app(
                            platform,
                            system,
                            &triple,
                            document,
                            &app,
                            match operation {
                                Operation::Deploy => {
                                    integration_base =
                                        wamn_registry::integration_artifact_base(platform_origin);
                                    (_, component_base) = wamn_registry::org_artifact_bases(org_origin);
                                    operation::App::Deploy {
                                        digest: digest.context("package digest is required")?,
                                        integration_base: &integration_base,
                                        component_base: &component_base,
                                        chart: platform.selected_chart.as_ref().expect("resolved deploy chart"),
                                    }
                                }
                                Operation::Apply => operation::App::Apply(
                                    digest.context("package digest is required")?,
                                ),
                                Operation::Diff => operation::App::Diff(digest),
                                Operation::Rollback => operation::App::Rollback(revision),
                                Operation::Stop => operation::App::Stop,
                                Operation::Reset | Operation::Recover | Operation::Close => {
                                    unreachable!("handled project operation")
                                }
                            },
                            &mut release,
                        )
                        .await
                    }
                }
            }
            .await;
            complete(&result, release).await?;
            result
        },
    ))
    .await
}

/// Environment operations that a worker can execute.
#[derive(Debug, Deserialize, Serialize)]
pub enum EnvOperation {
    #[serde(rename = "env.configure")]
    Configure,
    #[serde(rename = "project_env.deactivate")]
    Deactivate,
    #[serde(rename = "project_env.restore")]
    Restore,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreRequest {
    pub to: Option<chrono::DateTime<chrono::Utc>>,
    pub confirmed: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Task {
    #[serde(rename = "env.refresh")]
    EnvRefresh {
        inputs_digest: wamn_digest::Digest,
        env: EnvName,
        command_id: uuid::Uuid,
    },
    #[serde(rename = "env.compute")]
    EnvCompute {
        env: EnvName,
        command_id: uuid::Uuid,
        stop: bool,
    },
    ProjectOperation {
        operation: Operation,
        request: Request,
    },
    Env {
        operation: EnvOperation,
        project: wamn_registry::ProjectId,
        env: wamn_registry::EnvName,
        document: Option<Value>,
        app: Option<wamn_registry::AppName>,
        #[serde(default)]
        data: bool,
        restore: Option<RestoreRequest>,
    },
}

/// Execute an authorized task. Record outcomes before releasing the task's lock.
pub async fn execute_task(
    mut platform: Platform,
    org: &OrgId,
    org_origin: &str,
    platform_origin: &str,
    request: Task,
    mut complete: impl AsyncFnMut(&anyhow::Result<Value>, Option<WorkloadRelease>) -> anyhow::Result<()>,
) -> anyhow::Result<Value> {
    let env = match &request {
        Task::ProjectOperation { request, .. } => &request.env,
        Task::Env { env, .. } | Task::EnvRefresh { env, .. } | Task::EnvCompute { env, .. } => env,
    };
    let mut system = wamn_postgres::connect(&platform.system_transaction_url).await?;
    let (login_env, namespace): (bool, String) = sqlx::query_as(
        "SELECT registry.login_env() IS NOT DISTINCT FROM env, namespace
         FROM registry.env WHERE org=$1 AND env=$2",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .fetch_one(&mut system)
    .await
    .context("read worker environment mapping")?;
    ensure!(
        login_env && namespace == platform.cluster.namespace,
        "worker pod, system login and task must share the registry environment"
    );
    drop(system);
    match request {
        Task::EnvRefresh {
            env,
            command_id,
            inputs_digest,
        } => {
            refresh::run(
                &mut platform,
                org,
                &env,
                command_id,
                refresh::Mode::Refresh { inputs_digest },
            )
            .await
        }
        Task::EnvCompute {
            env,
            command_id,
            stop,
        } => {
            refresh::run(
                &mut platform,
                org,
                &env,
                command_id,
                refresh::Mode::Compute { stop },
            )
            .await
        }
        Task::ProjectOperation { operation, request } => {
            execute(
                org,
                org_origin,
                platform_origin,
                &mut platform,
                (operation, request),
                complete,
            )
            .await
        }
        Task::Env {
            operation: EnvOperation::Restore,
            project,
            env,
            restore,
            ..
        } => {
            let triple = Triple::new(org.clone(), env, project);
            let request = restore.context("restore request is absent")?;
            let deadline = operation::operation_job_deadline(&platform).await?;
            run_environment_task(
                &mut platform,
                org,
                &triple.env,
                deadline,
                false,
                async |platform, lock, deadline| {
                    super::restore::run(platform, lock, &triple, request, deadline).await
                },
                async |_, result| {
                    let result = result.map_err(|error| {
                        if error.is::<tokio::time::error::Elapsed>() {
                            error.context("Database restore timed out. Check the recovery Job and run env restore again to resume.")
                        } else {
                            error
                        }
                    });
                    complete(&result, None).await?;
                    result
                },
            )
            .await
        }
        Task::Env {
            operation: EnvOperation::Deactivate,
            project,
            env,
            data,
            ..
        } => {
            let triple = Triple::new(org.clone(), env, project);
            let messages = super::delete::deactivate(&mut platform, &triple, data).await?;
            Ok(json!({"messages":messages}))
        }
        Task::Env {
            operation: EnvOperation::Configure,
            project,
            env,
            document,
            app,
            ..
        } => {
            let triple = Triple::new(org.clone(), env, project);
            let document: EnvFile =
                serde_json::from_value(document.context("environment document is absent")?)?;
            document.require_valid()?;
            let selected = match &app {
                Some(app) => document.app_project(app)?,
                None => &document.projects[0].name,
            };
            ensure!(
                &triple.project == selected
                    && triple.org == document.org
                    && triple.env == document.env,
                "environment document differs from its authorized coordinate"
            );
            let deadline = operation::operation_job_deadline(&platform).await?;
            run_environment_task(
                &mut platform,
                org,
                &triple.env,
                deadline,
                false,
                async |platform, lock, _| {
                    require_active_env(lock, org, &triple.env).await?;
                    super::lifecycle::configure(platform, lock, document, app.as_ref()).await?;
                    Ok(json!({"configured":true}))
                },
                async |_, result| {
                    complete(&result, None).await?;
                    result
                },
            )
            .await
        }
    }
}

pub(super) async fn run_environment_task(
    platform: &mut Platform,
    org: &OrgId,
    env: &EnvName,
    job_deadline: Instant,
    wait_for_lock: bool,
    task: impl AsyncFnOnce(&mut Platform, &LifecycleLock, Instant) -> anyhow::Result<Value>,
    complete: impl AsyncFnOnce(&str, anyhow::Result<Value>) -> anyhow::Result<Value>,
) -> anyhow::Result<Value> {
    let deadline = job_deadline - ENV_RESULT_TIME;
    let limit = "environment task reached its time limit";
    let lock = timeout_at(deadline, async {
        let url = &platform.system_database_url;
        if wait_for_lock {
            LifecycleLock::wait_for_env(wamn_postgres::connect(url).await?, org, env).await
        } else {
            LifecycleLock::open(DatabaseConnection::Direct(url), org, env).await
        }
    })
    .await
    .context(limit)??;
    let result = timeout_at(deadline, lock.protect(task(platform, &lock, deadline)))
        .await
        .context(limit)
        .and_then(|result| result);
    let result = complete(&platform.system_transaction_url, result).await;
    lock.release().await;
    result
}
