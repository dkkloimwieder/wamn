//! Execute a project operation against applied registry configuration.

use super::{
    Platform, capture_gap,
    database::DatabaseConnection,
    document::{EnvDocument, EnvFile, WorkloadRelease},
    operation,
    runtime::resolve_platform,
};
use crate::registry::lifecycle_lock::LifecycleLock;
use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wamn_registry::{OrgId, Triple};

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

    pub fn parse(operation: &str) -> Option<Self> {
        Some(match operation {
            "app.deploy" => Self::Deploy,
            "app.rollback" => Self::Rollback,
            "app.stop" => Self::Stop,
            "schema.diff" => Self::Diff,
            "schema.apply" => Self::Apply,
            "schema.reset" => Self::Reset,
            "capture_gap.recover" => Self::Recover,
            "capture_gap.close" => Self::Close,
            _ => return None,
        })
    }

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

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Task {
    ProjectOperation {
        operation: Operation,
        request: Request,
    },
    Env {
        operation: String,
        project: wamn_registry::ProjectId,
        env: wamn_registry::EnvName,
        document: Option<Value>,
        app: Option<wamn_registry::AppName>,
        disposable: Option<bool>,
        #[serde(default)]
        data: bool,
    },
}

/// Execute an authorized task. Record the project outcome before releasing its lock.
pub async fn execute_task(
    mut platform: Platform,
    org: &OrgId,
    org_origin: &str,
    platform_origin: &str,
    request: Task,
    complete: impl AsyncFnMut(&anyhow::Result<Value>, Option<WorkloadRelease>) -> anyhow::Result<()>,
) -> anyhow::Result<Value> {
    let env = match &request {
        Task::ProjectOperation { request, .. } => &request.env,
        Task::Env { env, .. } => env,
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
            operation,
            project,
            env,
            document,
            app,
            disposable,
            data,
        } => {
            let triple = wamn_registry::Triple::new(org.clone(), env, project);
            if operation == "project_env.deactivate" {
                let messages = super::delete::deactivate(&mut platform, &triple, data).await?;
                return Ok(json!({"messages":messages}));
            }
            ensure!(
                operation == "env.configure",
                "unknown environment lifecycle operation"
            );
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
            super::lifecycle::configure(&mut platform, document, app.as_ref(), disposable).await?;
            Ok(json!({"configured":true}))
        }
    }
}
