//! Writes to project principal rows.

use sqlx::types::Uuid;
use wamn_identity_protocol::PrincipalId;

use wamn_authentication::identity_error::IdentityError;
use wamn_authentication::identity_error::database_error;

use wamn_authentication::administration::AppUser;

const USER_ROW_SQL: &str = "INSERT INTO platform.\"user\" \
    (id, issuer, sub, type, email, display_name) VALUES ($1, $2, $3, 'user', $4, $5) \
    ON CONFLICT (id) DO UPDATE SET active = true \
    WHERE platform.\"user\".type = 'user' AND NOT platform.\"user\".active";

/// Insert or reactivate a projected user, preserving its identity and creation stamps.
pub async fn write_user(
    client: &mut sqlx::PgConnection,
    issuer: &str,
    user: AppUser<'_>,
) -> Result<(), IdentityError> {
    sqlx::query(USER_ROW_SQL)
        .bind(Uuid::from(*user.principal_id))
        .bind(issuer)
        .bind(user.principal_id.to_string())
        .bind(user.email)
        .bind(user.display_name)
        .execute(&mut *client)
        .await
        .map(|result| result.rows_affected())
        .map_err(|error| database_error(&error))?;
    Ok(())
}

/// Retain the user row for stamps and revoke its authority in the open transaction.
pub(super) async fn disable_project_user(
    client: &mut sqlx::PgConnection,
    principal_id: &PrincipalId,
) -> Result<(), IdentityError> {
    let principal = Uuid::from(*principal_id);
    let disabled = sqlx::query(
        r#"UPDATE platform."user" SET active = false
           WHERE id = $1 AND type = 'user' AND active"#,
    )
    .bind(principal)
    .execute(&mut *client)
    .await
    .map_err(|error| database_error(&error))?;
    if disabled.rows_affected() == 0 {
        return Ok(());
    }
    sqlx::query("DELETE FROM platform.user_role WHERE user_id = $1")
        .bind(principal)
        .execute(client)
        .await
        .map_err(|error| database_error(&error))?;
    Ok(())
}

/// Disable the services referenced by connections in the retained database.
pub async fn disable_connection_services(
    project: &mut sqlx::PgConnection,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"UPDATE platform."user" u SET active=false
           FROM platform.connection c
           WHERE u.id=c.service_principal_id AND u.issuer='wamn'
             AND u.type='service' AND u.active"#,
    )
    .execute(project)
    .await?;
    Ok(())
}
