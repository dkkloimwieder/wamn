//! System and project databases installed by the product installers.

use crate::containers::{Postgres, validate_database_name};
use crate::database;

/// Install the control store in a new `wamn_system` database and return its administrator URL.
pub async fn system(postgres: &Postgres) -> url::Url {
    let url = database::bootstrap_system(postgres).await.unwrap();
    let mut admin = wamn_postgres::connect(url.as_str()).await.unwrap();
    wamn_platform_install::provision_system::install_control_store(&mut admin)
        .await
        .unwrap();
    url
}

/// Install the project schemas in a new database `name` and return its administrator URL.
pub async fn project(postgres: &Postgres, name: &str) -> url::Url {
    validate_database_name(name).unwrap();
    database::install_project(
        postgres,
        name,
        wamn_env::platform_env::HostCapacity::default(),
    )
    .await
    .unwrap();
    database::database_admin_url(postgres, name).unwrap()
}

/// Resolve the fixed principal ID that a fixture uses.
pub async fn platform_principal_id(
    connection: &mut sqlx::PgConnection,
    name: &str,
) -> Result<wamn_identity_protocol::PrincipalId, sqlx::Error> {
    sqlx::query_scalar::<_, sqlx::types::Uuid>("SELECT wamn_authority.platform_principal($1)")
        .bind(name)
        .fetch_one(connection)
        .await
        .map(wamn_identity_protocol::PrincipalId::from)
}

/// Begin a fixture write under its principal and operation.
pub async fn transaction<'connection>(
    connection: &'connection mut sqlx::PgConnection,
    principal: &wamn_identity_protocol::PrincipalId,
    operation: &str,
) -> Result<sqlx::Transaction<'connection, sqlx::Postgres>, sqlx::Error> {
    let mut transaction = sqlx::Connection::begin(connection).await?;
    wamn_postgres::bind_transaction_identity(
        &mut transaction,
        principal,
        "",
        "fixture",
        Some(operation),
        None,
    )
    .await?;
    Ok(transaction)
}
