//! Periodic maintenance of the org's project databases.

use crate::connections::{
    credential_cleanup::collect, credentials::KubernetesStore, project::retired_credentials,
};
use sqlx::Connection as _;
use sqlx::postgres::PgConnectOptions;
use std::{collections::HashMap, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};
use wamn_authentication::administration::AppTarget;
use wamn_env::prune_record_history::{expire_write_log, prune};
use wamn_registry::{OrgId, Triple, instance_suffix::InstanceSuffix};

#[cfg(test)]
mod tests;

const DATABASE_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_LOG_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) type HistoryPositions = HashMap<(Triple, InstanceSuffix), (String, String)>;

async fn set_statement_timeout(
    connection: &mut sqlx::PgConnection,
    duration: Duration,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT set_config('statement_timeout', $1, false)")
        .bind(duration.as_millis().max(1).to_string())
        .execute(connection)
        .await?;
    Ok(())
}

async fn prune_identities(
    connection: &mut sqlx::PgConnection,
    namespace: &str,
) -> anyhow::Result<()> {
    let mut transaction = connection.begin().await?;
    crate::control_sql::prune_transaction_identities(&mut transaction).await?;
    let retired = retired_credentials(&mut transaction).await?;
    transaction.commit().await?;
    collect(&KubernetesStore::in_namespace(namespace), retired).await;
    Ok(())
}

/// Reconcile authority and run retention in each active project environment.
pub(crate) async fn identities<F>(
    system: &sqlx::PgPool,
    org: &OrgId,
    issuer: &str,
    history: &mut HistoryPositions,
    login: impl Fn(Triple, InstanceSuffix) -> F,
) -> anyhow::Result<()>
where
    F: Future<Output = (Triple, InstanceSuffix, anyhow::Result<PgConnectOptions>)>,
{
    let deployments = crate::control_sql::project_deployments(system, org).await?;
    let mut previous = std::mem::take(history);
    for deployment in deployments {
        let mut position = previous.remove(&deployment);
        let (triple, instance, login) = login(deployment.0, deployment.1).await;
        let result = async {
            let login: wamn_postgres::ConnectionInput<'static> = login?.into();
            let deadline = Instant::now() + DATABASE_TIMEOUT;
            let mut project = timeout_at(deadline, wamn_postgres::connect(login)).await??;
            let mut registry = system.acquire().await?;
            let namespace =
                wamn_env::registry::deployment::namespace(&mut registry, &triple.org, &triple.env)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("env {} has no namespace", triple.env))?;
            drop(registry);
            if let Err(error) = timeout_at(deadline, prune_identities(&mut project, &namespace))
                .await
                .unwrap_or_else(|error| Err(error.into()))
            {
                tracing::warn!(%error, %triple, "transaction identity retention failed");
            }
            let authority = timeout(DATABASE_TIMEOUT, async {
                let mut system = system.acquire().await?;
                wamn_env::env_fill::fill(
                    &mut system,
                    &mut project,
                    issuer,
                    AppTarget {
                        org: &triple.org,
                        project: &triple.project,
                        env: &triple.env,
                    },
                )
                .await
            })
            .await;

            let deadline = Instant::now() + DATABASE_TIMEOUT;
            if let Err(error) = timeout(WRITE_LOG_TIMEOUT, async {
                set_statement_timeout(&mut project, WRITE_LOG_TIMEOUT).await?;
                expire_write_log(&mut project).await
            })
            .await
            .unwrap_or_else(|error| Err(error.into()))
            {
                tracing::warn!(%error, %triple, "write log retention failed");
            }
            if let Err(error) = timeout_at(deadline, async {
                let remaining = deadline.saturating_duration_since(Instant::now());
                set_statement_timeout(&mut project, remaining).await?;
                prune(&mut project, &mut position).await
            })
            .await
            .unwrap_or_else(|error| Err(error.into()))
            {
                tracing::warn!(%error, %triple, "record history retention failed");
            }
            authority?
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, %triple, "project authority reconciliation failed");
        }
        if let Some(position) = position {
            history.insert((triple, instance), position);
        }
    }
    Ok(())
}
