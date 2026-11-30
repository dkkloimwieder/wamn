//! Project database identities and authority projection
//! (docs/architecture/overview.md#organization-membership-and-administration).
//!
//! System writers commit authority before projection. Control routes hold the
//! membership lock across project writes. Bulk reconciliation releases the
//! locks before it starts the project transaction.

pub mod service;

mod user;
pub use user::{disable_connection_services, write_user};

use wamn_authentication::administration::{
    AppTarget, AppUser, ProjectAuthority, project_administration, read_project_authority,
};
use wamn_identity_protocol::PrincipalId;

use wamn_authentication::identity_error::IdentityError;

/// Rebuild one principal's application authority from a locked system transaction.
/// Loss of access disables the retained user and removes its role assignments.
/// The caller locks membership before opening the application transaction and
/// commits the application transaction before ending the system transaction.
pub async fn project_authority(
    system: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    target: &mut sqlx::PgConnection,
    coordinate: AppTarget<'_>,
    principal: &PrincipalId,
    issuer: &str,
) -> Result<(), IdentityError> {
    crate::identity::org::lock_membership(system, principal, coordinate.org).await?;
    let authority = read_project_authority(system, coordinate, principal).await?;
    write_project_authority(target, principal, issuer, authority.as_ref()).await
}

/// Write the user's authority in the caller's project transaction.
/// If access is absent, disable the user and remove its role assignments.
pub async fn write_project_authority(
    target: &mut sqlx::PgConnection,
    principal: &PrincipalId,
    issuer: &str,
    authority: Option<&ProjectAuthority>,
) -> Result<(), IdentityError> {
    let Some(authority) = authority else {
        return user::disable_project_user(target, principal).await;
    };
    let user = AppUser {
        principal_id: principal,
        email: &authority.email,
        display_name: &authority.display_name,
    };
    write_user(target, issuer, user).await?;
    project_administration(target, principal, authority.admin).await
}
