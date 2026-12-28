//! Control authority: who may administer an org
//! (docs/architecture/execution.md#control-sessions).
//!
//! Org admins administer every environment. Project admins administer
//! only the project environments named by their grants.

use sqlx::Row as _;
use sqlx::types::Uuid;
use wamn_identity_protocol::records::ProjectSummary;

use crate::control_admission::ORG_ADMIN_ROLE;
use wamn_authentication::identity_error::IdentityError;
use wamn_authentication::identity_error::database_error;
use wamn_identity_protocol::PrincipalId;

const CONTROL_PROJECTS_SQL: &str = "SELECT p.id,
    COALESCE(array_agg(e.env ORDER BY e.env) FILTER (WHERE e.env IS NOT NULL), ARRAY[]::text[])
    FROM registry.project p LEFT JOIN registry.project_env e
      ON e.org=p.org AND e.project=p.id AND e.active AND identity.is_project_admin($1,p.org,e.env,p.id)
    WHERE p.org=$2 AND p.active AND ($3::text IS NULL OR p.id>$3)
      AND ($4 OR e.env IS NOT NULL)
    GROUP BY p.id ORDER BY p.id LIMIT $5";

const ORG_PROJECTS_SQL: &str = "SELECT p.id, p.active FROM registry.project p WHERE p.org = $1 \
    AND ($2::text IS NULL OR p.id > $2) ORDER BY p.id LIMIT $3";

const ORG_ADMIN_SQL: &str = "SELECT EXISTS (SELECT 1 FROM identity.org_role r \
    JOIN identity.principal p ON p.id = r.principal_id \
    JOIN registry.org o ON o.id = r.org AND o.active \
    WHERE r.principal_id = $1 AND r.org = $2 AND r.role = $3 \
    AND p.type = 'user' AND p.active \
    AND EXISTS (SELECT 1 FROM identity.org_membership m WHERE m.principal_id=p.id AND m.org=$2 AND m.active))";

/// Read a keyset page, or all rows when the limit is absent.
pub async fn control_projects_page(
    client: &mut sqlx::PgConnection,
    principal_id: &PrincipalId,
    org: &wamn_registry::OrgId,
    org_admin: bool,
    after: Option<&wamn_registry::ProjectId>,
    limit: Option<i64>,
) -> Result<Vec<(wamn_registry::ProjectId, Vec<String>)>, IdentityError> {
    sqlx::query(CONTROL_PROJECTS_SQL)
        .bind(Uuid::from(*principal_id))
        .bind(org.as_str())
        .bind(after.map(wamn_registry::ProjectId::as_str))
        .bind(org_admin)
        .bind(limit)
        .fetch_all(&mut *client)
        .await
        .map_err(|error| database_error(&error))?
        .iter()
        .map(|row| {
            let project = row
                .try_get::<String, _>(0)
                .and_then(|value| wamn_postgres::decode_text(value, 0))
                .map_err(|error| database_error(&error))?;
            Ok((
                project,
                row.try_get(1).map_err(|error| database_error(&error))?,
            ))
        })
        .collect::<Result<_, _>>()
}

/// Whether the active user principal holds `org-admin` in the active org.
pub async fn is_org_admin(
    client: &mut sqlx::PgConnection,
    principal_id: &PrincipalId,
    org: &wamn_registry::OrgId,
) -> Result<bool, IdentityError> {
    sqlx::query(ORG_ADMIN_SQL)
        .bind(Uuid::from(*principal_id))
        .bind(org.as_str())
        .bind(ORG_ADMIN_ROLE)
        .fetch_one(&mut *client)
        .await
        .map_err(|error| database_error(&error))?
        .try_get(0)
        .map_err(|error| database_error(&error))
}

/// Whether the caller administers the named project environment.
pub async fn is_project_admin(
    client: &mut sqlx::PgConnection,
    principal_id: &PrincipalId,
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
) -> Result<bool, IdentityError> {
    sqlx::query("SELECT identity.is_project_admin($1,$2,$3,$4)")
        .bind(Uuid::from(*principal_id))
        .bind(org.as_str())
        .bind(env.as_str())
        .bind(project.as_str())
        .fetch_one(&mut *client)
        .await
        .map_err(|error| database_error(&error))?
        .try_get(0)
        .map_err(|error| database_error(&error))
}

/// Read a keyset page, or all rows when the limit is absent.
pub async fn org_projects_page(
    client: &mut sqlx::PgConnection,
    org: &wamn_registry::OrgId,
    after: Option<&str>,
    limit: Option<i64>,
) -> Result<Vec<ProjectSummary>, IdentityError> {
    sqlx::query(ORG_PROJECTS_SQL)
        .bind(org.as_str())
        .bind(after)
        .bind(limit)
        .fetch_all(&mut *client)
        .await
        .map_err(|error| database_error(&error))?
        .iter()
        .map(|row| {
            Ok(ProjectSummary {
                name: row
                    .try_get::<String, _>(0)
                    .and_then(|value| wamn_postgres::decode_text(value, 0))
                    .map_err(|error| database_error(&error))?,
                active: row.try_get(1).map_err(|error| database_error(&error))?,
            })
        })
        .collect::<Result<_, IdentityError>>()
}
