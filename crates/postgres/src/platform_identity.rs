//! Platform component identities bound to the transaction that writes.

use postgres_protocol::escape::escape_literal;
use sqlx::PgConnection;
use wamn_identity_protocol::PlatformComponent;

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
    sqlx::query(
        "INSERT INTO platform.tx_identity (principal_id, role, app, operation) \
         VALUES (wamn_authority.platform_principal($1), '', $2, $3)",
    )
    .bind(component.principal_name())
    .bind(app)
    .bind(operation)
    .execute(connection)
    .await?;
    Ok(())
}

/// Render a component binding for a transaction batch.
pub fn bind_platform_principal_sql(component: PlatformComponent) -> String {
    let mut statement = platform_identity_sql(component);
    statement.push_str(";\n");
    statement
}

pub(crate) fn platform_identity_sql(component: PlatformComponent) -> String {
    let name = escape_literal(&component.principal_name());
    format!(
        "INSERT INTO platform.tx_identity (principal_id, role, app, operation) \
         VALUES (wamn_authority.platform_principal({name}), '', '', {name})"
    )
}
