//! Periodic maintenance of the org's project databases.

use crate::connections::project::delete_retired_credentials;
use sqlx::Connection as _;
use sqlx::postgres::PgConnectOptions;
use std::{collections::HashMap, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};
use wamn_authentication::administration::{AppTarget, write_env_status};
use wamn_env::prune_record_history::{expire_write_log, prune};
use wamn_postgres::provisioning_transaction::provisioning_transaction;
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

async fn prune_credentials(connection: &mut sqlx::PgConnection) -> anyhow::Result<()> {
    let mut transaction = connection.begin().await?;
    sqlx::raw_sql("SET LOCAL statement_timeout = '5s'")
        .execute(&mut *transaction)
        .await?;
    delete_retired_credentials(&mut transaction).await?;
    transaction.commit().await?;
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
    let deployments = crate::control_sql::status_mirrors(system, org, None, None).await?;
    let mut previous = std::mem::take(history);
    for mirror in deployments {
        let deployment = (
            Triple::new(org.clone(), mirror.env, mirror.project),
            mirror.instance,
        );
        let mut position = previous.remove(&deployment);
        let (triple, instance, login) = login(deployment.0, deployment.1).await;
        let result = async {
            let login: wamn_postgres::ConnectionInput<'static> = login?.into();
            let deadline = Instant::now() + DATABASE_TIMEOUT;
            let mut project = wamn_postgres::connect(login).await?;
            if let Err(error) = timeout_at(deadline, prune_credentials(&mut project))
                .await
                .unwrap_or_else(|error| Err(error.into()))
            {
                tracing::warn!(%error, %triple, "credential retention failed");
            }
            if let Err(error) = timeout(DATABASE_TIMEOUT, async {
                let mut tx = provisioning_transaction(&mut project).await?;
                write_env_status(&mut tx, mirror.active, mirror.version).await?;
                tx.commit().await?;
                anyhow::Ok(())
            })
            .await
            .unwrap_or_else(|error| Err(error.into()))
            {
                tracing::warn!(%error, %triple, "project status reconciliation failed");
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
