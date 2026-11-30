//! Project membership projection under system authority.

use sqlx::Connection as _;
use std::collections::BTreeSet;
use uuid::Uuid;
use wamn_authentication::administration::{AppTarget, read_project_authority};
use wamn_identity::identity::app;
use wamn_identity::identity::org::{lock_membership, lock_org_memberships};
use wamn_identity_protocol::PrincipalId;

/// Reconcile member rows in one project environment from current system authority.
pub async fn fill(
    system: &mut sqlx::PgConnection,
    project: &mut sqlx::PgConnection,
    issuer: &str,
    target: AppTarget<'_>,
) -> anyhow::Result<()> {
    let mut principals: BTreeSet<Uuid> =
        sqlx::query_scalar("SELECT id FROM platform.\"user\" WHERE type='user' AND active")
            .fetch_all(&mut *project)
            .await?
            .into_iter()
            .collect();

    let mut system = system.begin().await?;
    lock_org_memberships(&mut system, target.org).await?;
    principals.extend(
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM identity.principal WHERE identity.project_access_grant(id,$1,$2,$3)",
        )
        .bind(target.org.as_str())
        .bind(target.env.as_str())
        .bind(target.project.as_str())
        .fetch_all(&mut *system)
        .await?,
    );
    let mut authorities = Vec::with_capacity(principals.len());
    for id in principals {
        let id = PrincipalId::from(id);
        lock_membership(&mut system, &id, target.org).await?;
        let authority = read_project_authority(&mut system, target, &id).await?;
        authorities.push((id, authority));
    }
    system.commit().await?;

    let mut project = project.begin().await?;
    wamn_postgres::bind_platform_principal(
        &mut project,
        wamn_principal::PlatformComponent::Provisioning,
    )
    .await?;
    for (id, authority) in authorities {
        app::write_project_authority(&mut project, &id, issuer, authority.as_ref()).await?;
    }
    project.commit().await?;
    Ok(())
}
