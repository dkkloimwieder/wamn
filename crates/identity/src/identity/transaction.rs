//! Caller identity for native reads of protected platform records.

use sqlx::Connection as _;
use wamn_identity_protocol::PlatformComponent;

const AUTHORITY_READ: &str = "admin:authority-read";

/// Read a protected platform record under its caller on a pooled connection.
pub async fn read_pool(
    pool: &sqlx::PgPool,
    principal: &wamn_identity_protocol::PrincipalId,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    read(
        pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?,
        principal,
    )
    .await
}

/// Read a protected platform record under its caller on a dedicated connection.
pub async fn read_connection<'connection>(
    connection: &'connection mut sqlx::PgConnection,
    principal: &wamn_identity_protocol::PrincipalId,
) -> Result<sqlx::Transaction<'connection, sqlx::Postgres>, sqlx::Error> {
    read(
        connection
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?,
        principal,
    )
    .await
}

/// Read a protected platform record as a platform component.
pub async fn read_platform_connection(
    connection: &mut sqlx::PgConnection,
    component: PlatformComponent,
) -> Result<sqlx::Transaction<'_, sqlx::Postgres>, sqlx::Error> {
    let mut transaction = connection
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .await?;
    wamn_postgres::bind_platform_identity(&mut transaction, component, "", Some(AUTHORITY_READ))
        .await?;
    read_only(transaction).await
}

async fn read<'connection>(
    mut transaction: sqlx::Transaction<'connection, sqlx::Postgres>,
    principal: &wamn_identity_protocol::PrincipalId,
) -> Result<sqlx::Transaction<'connection, sqlx::Postgres>, sqlx::Error> {
    wamn_postgres::bind_transaction_identity(
        &mut transaction,
        principal,
        "",
        "",
        Some(AUTHORITY_READ),
        None,
    )
    .await?;
    read_only(transaction).await
}

async fn read_only(
    mut transaction: sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<sqlx::Transaction<'_, sqlx::Postgres>, sqlx::Error> {
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *transaction)
        .await?;
    Ok(transaction)
}
