//! Org project definitions and environment state in the system database.
//!
//! Control routes call these functions inside the caller's transaction and
//! under the caller's bound actor.

use wamn_authentication::identity_error::database_error;
use wamn_authentication::identity_error::{IdentityError, IdentityErrorType, IdentityRefusal};
use wamn_identity::identity::org::{lock_org_memberships, require_env_in_project};

/// Create an org-level project definition. An existing project is refused.
pub async fn create_project(
    client: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
) -> Result<(), IdentityError> {
    let active: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM registry.org WHERE id=$1 AND active)")
            .bind(org.as_str())
            .fetch_one(&mut *client)
            .await
            .map_err(|error| database_error(&error))?;
    if !active {
        return Err(IdentityError::new(
            IdentityErrorType::NotFound,
            format!("org {org} is not active"),
        ));
    }
    lock_org_memberships(client, org).await?;
    let created = sqlx::query(
        "INSERT INTO registry.project (org, id) VALUES ($1, $2)
         ON CONFLICT (org, id) DO NOTHING",
    )
    .bind(org.as_str())
    .bind(project.as_str())
    .execute(client)
    .await
    .map_err(|error| database_error(&error))?;
    if created.rows_affected() == 0 {
        return Err(IdentityError::refused(
            IdentityErrorType::Conflict,
            IdentityRefusal::ProjectExists,
            format!("project {project} exists in org {org}"),
        ));
    }
    Ok(())
}

/// Active project deployments of `org`, optionally limited to one project.
pub async fn org_project_envs(
    client: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    project: Option<&wamn_registry::ProjectId>,
) -> Result<Vec<(wamn_registry::ProjectId, wamn_registry::EnvName)>, IdentityError> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT project, env FROM registry.project_env \
    WHERE org = $1 AND active AND ($2::text IS NULL OR project = $2) ORDER BY project, env",
    )
    .bind(org.as_str())
    .bind(project.map(wamn_registry::ProjectId::as_str))
    .fetch_all(&mut *client)
    .await
    .and_then(|rows| {
        rows.into_iter()
            .map(|(project, env)| {
                Ok((
                    wamn_postgres::decode_text(project, 0)?,
                    wamn_postgres::decode_text(env, 1)?,
                ))
            })
            .collect()
    })
    .map_err(|error| database_error(&error))
}

/// Resolve the named environment for a status change within the project.
pub async fn status_envs(
    client: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
) -> Result<Vec<wamn_registry::EnvName>, IdentityError> {
    require_env_in_project(client, org, project, env).await?;
    Ok(vec![env.clone()])
}

/// Write the status of the named environments of one project of `org`.
/// After the last deletion, activation can use the recorded project coordinate.
pub async fn set_env_status(
    client: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    envs: &[wamn_registry::EnvName],
    active: bool,
) -> Result<(), IdentityError> {
    let updated = sqlx::query(
        "UPDATE registry.env e SET active = $4
         WHERE e.org = $1 AND e.env = ANY($3) AND EXISTS (
             SELECT FROM registry.project_env p
             WHERE p.org=e.org AND p.env=e.env AND p.project=$2
               AND (p.active OR ($4 AND NOT EXISTS (
                   SELECT FROM registry.project_env d WHERE d.org=e.org AND d.env=e.env AND d.active
               )))
         )",
    )
    .bind(org.as_str())
    .bind(project.as_str())
    .bind(
        envs.iter()
            .map(wamn_registry::EnvName::as_str)
            .collect::<Vec<_>>(),
    )
    .bind(active)
    .execute(&mut *client)
    .await
    .map_err(|error| database_error(&error))?;
    if updated.rows_affected() == 0 {
        return Err(IdentityError::refused(
            IdentityErrorType::NotFound,
            IdentityRefusal::EnvNotFound,
            "no deployment matched the environment status change",
        ));
    }
    Ok(())
}
