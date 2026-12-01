//! Database operations and guarded sessions used by deployment.

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use wamn_postgres::database::ConnectionConfig;

/// Restrict database access, install the project schema when needed, and grant workload access.
/// The owner connection must authenticate as the project migration login.
///
/// # Errors
/// Returns an error if a workload login is unavailable or PostgreSQL rejects project setup.
pub async fn configure_database(
    client: &mut PgConnection,
    owner: &ConnectionConfig,
    unconfigured: bool,
) -> anyhow::Result<()> {
    let connections = crate::provision_project_env::workload::connections(owner)?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(crate::project_setup::privilege_sql(
        &owner.database,
    )))
    .execute(&mut *client)
    .await?;
    if unconfigured {
        crate::project_setup::install_project(client).await?;
    }
    crate::project_setup::grant(client, &connections).await
}

#[derive(Debug)]
pub(crate) enum DatabaseConnection<'a> {
    Direct(&'a str),
    Wait { input: &'a str, database: &'a str },
    Delete { input: &'a str, data: bool },
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct PendingCaptureGap {
    pub created_at: DateTime<Utc>,
    pub reason: String,
    pub start_lsn: Option<String>,
    pub start_at: DateTime<Utc>,
}

#[derive(Debug)]
pub(crate) enum CaptureStatus {
    NewGap {
        reason: String,
        confirmed: Option<String>,
    },
    PendingGap {
        gap: PendingCaptureGap,
        repaired_position: Option<String>,
    },
}

#[derive(Debug)]
pub struct ConnectionBinding {
    pub id: String,
    pub integration_type: String,
    pub parameters: serde_json::Value,
    pub target: String,
    pub authority: Option<String>,
}

#[derive(Debug)]
pub struct IntegrationBinding {
    pub integration_type: String,
    pub runtime: String,
    pub schema: Option<serde_json::Value>,
    pub digest: Option<String>,
    pub exclusive: bool,
    pub exports: Vec<String>,
    pub write_interfaces: Vec<String>,
    pub placement: String,
}

/// Reason recorded when a capture position is absent.
pub const MISSING_CAPTURE_REASON: &str = "missing";
