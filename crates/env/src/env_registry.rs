//! PostgreSQL registry operations for environment deployment.

use crate::registry::deployment;
use anyhow::Context as _;
use wamn_registry::{ProjectId, Triple, instance_suffix::InstanceSuffix};

pub(crate) async fn require_active_project(
    connection: &mut sqlx::PgConnection,
    triple: &Triple,
) -> anyhow::Result<()> {
    let active: bool = sqlx::query_scalar(
        "SELECT p.active AND o.active FROM registry.project p JOIN registry.org o ON o.id=p.org
         WHERE p.org=$1 AND p.id=$2",
    )
    .bind(triple.org.as_str())
    .bind(triple.project.as_str())
    .fetch_optional(connection)
    .await
    .context("read project activity")?
    .with_context(|| {
        format!(
            "project {}/{} does not exist; create it with project.create first",
            triple.org, triple.project
        )
    })?;
    check_project_activity(&triple.project, active)
}

pub(crate) fn check_project_activity(project: &ProjectId, active: bool) -> anyhow::Result<()> {
    anyhow::ensure!(active, "Project {project} is inactive. Activate it first.");
    Ok(())
}

/// Record the deployment of an existing project in a provisioned environment.
///
/// Returns the stored instance suffix. A new or re-added deployment uses `candidate`.
pub(crate) async fn record_project_env(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    triple: &Triple,
    target: &str,
    candidate: &InstanceSuffix,
    prod: bool,
    disposable: bool,
) -> anyhow::Result<InstanceSuffix> {
    deployment::namespace(transaction, &triple.org, &triple.env)
        .await?
        .with_context(|| format!("env {}/{} is not provisioned", triple.org, triple.env))?;
    require_active_project(transaction, triple).await?;
    let target_id = deployment::target_id(transaction, target)
        .await
        .context("read deployment target")?
        .with_context(|| format!("target {target:?} is not registered"))?;
    let result = deployment::record(
        transaction,
        &deployment::Registration {
            triple,
            instance_suffix: candidate,
            prod,
            disposable,
            target_id: &target_id,
        },
    )
    .await;
    match result {
        Err(sqlx::Error::RowNotFound) => anyhow::bail!(
            "environment {}/{} is missing or its provisioned prod value differs from the file",
            triple.org,
            triple.env
        ),
        result => result.context("record project deployment"),
    }
}
