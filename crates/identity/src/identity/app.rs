//! Project database identities and authority projection
//! (docs/architecture/overview.md#organization-membership-and-administration).
//!
//! System reads release membership locks before the project transaction.
//! The project transaction skips authority older than its stored version.

pub mod service;

mod user;
pub use user::{disable_connection_services, write_user};

use sqlx::types::Uuid;
use wamn_authentication::administration::{
    AppUser, VersionedProjectAuthority, project_administration,
};
use wamn_identity_protocol::PrincipalId;

use wamn_authentication::identity_error::{IdentityError, database_error};

/// Write the user's authority in the caller's project transaction.
/// If access is absent, disable the user and remove its role assignments.
pub async fn write_project_authority(
    target: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &PrincipalId,
    issuer: &str,
    snapshot: &VersionedProjectAuthority,
) -> Result<(), IdentityError> {
    let id = Uuid::from(*principal);
    let previous: Option<i64> = sqlx::query_scalar(
        "SELECT version FROM platform.user_authority_version WHERE principal_id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **target)
    .await
    .map_err(|error| database_error(&error))?;
    sqlx::query(
        "INSERT INTO platform.user_authority_version AS stored (principal_id, version) VALUES ($1, $2)
         ON CONFLICT (principal_id) DO UPDATE SET version = EXCLUDED.version
         WHERE stored.version < EXCLUDED.version",
    )
    .bind(id)
    .bind(snapshot.version)
    .execute(&mut **target)
    .await
    .map_err(|error| database_error(&error))?;
    // The upsert locks the row even when it skips the update.
    let version: i64 = sqlx::query_scalar(
        "SELECT version FROM platform.user_authority_version WHERE principal_id = $1",
    )
    .bind(id)
    .fetch_one(&mut **target)
    .await
    .map_err(|error| database_error(&error))?;
    if version != snapshot.version {
        return Ok(());
    }
    let Some(authority) = &snapshot.authority else {
        return user::disable_project_user(target, principal).await;
    };
    if let (Some(applied), Some(loss)) = (previous, snapshot.loss_version)
        && loss > applied
    {
        sqlx::query("DELETE FROM platform.user_role WHERE user_id = $1")
            .bind(id)
            .execute(&mut **target)
            .await
            .map_err(|error| database_error(&error))?;
    }
    let user = AppUser {
        principal_id: principal,
        email: &authority.email,
        display_name: &authority.display_name,
    };
    write_user(target, issuer, user).await?;
    project_administration(target, principal, authority.admin).await
}
