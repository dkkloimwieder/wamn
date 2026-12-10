//! Platform component identities bound to the transaction that writes.

use postgres_protocol::escape::escape_literal;
use sqlx::PgConnection;
use wamn_identity_protocol::PlatformComponent;

use crate::transaction_identity::caller_settings_expressions;

/// Bind a component as the caller and operation in the open transaction.
pub async fn bind_platform_principal(
    connection: &mut PgConnection,
    component: PlatformComponent,
) -> Result<(), sqlx::Error> {
    let statement = bind_platform_principal_sql(component);
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
        .execute(connection)
        .await?;
    Ok(())
}

/// Bind a platform caller with the supplied application and operation.
pub async fn bind_platform_identity(
    connection: &mut PgConnection,
    component: PlatformComponent,
    app: &str,
    operation: Option<&str>,
) -> Result<(), sqlx::Error> {
    let statement = format!(
        "SELECT {}",
        caller_settings_expressions([
            "wamn_authority.platform_principal($1)::text",
            "''",
            "$2",
            "COALESCE($3, '')",
            "''",
        ])
    );
    sqlx::query(sqlx::AssertSqlSafe(statement))
        .bind(component.principal_name())
        .bind(app)
        .bind(operation)
        .execute(connection)
        .await?;
    Ok(())
}

/// Render a component binding for a transaction batch.
pub fn bind_platform_principal_sql(component: PlatformComponent) -> String {
    format!("SELECT {};\n", platform_caller_sql(component))
}

/// Render the caller settings of a component that is also the operation.
pub(crate) fn platform_caller_sql(component: PlatformComponent) -> String {
    let name = escape_literal(&component.principal_name());
    caller_settings_expressions([
        format!("wamn_authority.platform_principal({name})::text"),
        "''".to_owned(),
        "''".to_owned(),
        name,
        "''".to_owned(),
    ])
}
