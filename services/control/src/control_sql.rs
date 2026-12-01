//! PostgreSQL operations used by the control service.

use sqlx::{PgConnection, PgPool, types::Json};
use uuid::Uuid;
use wamn_identity_protocol::PrincipalId;
use wamn_registry::{EnvName, OrgId, ProjectId, Triple, instance_suffix::InstanceSuffix};
use wamn_routes::host_wire::{
    EnvListResultEnvState, UserAccessEnv, UserAccessProject, UserAccessRequest,
};

use crate::paging::ListPage;

#[derive(sqlx::FromRow)]
struct UserAccessRow {
    project: String,
    active: bool,
    project_admin: bool,
    envs: Json<Vec<UserAccessEnv>>,
}

/// Read the projects the caller can administer and the addressed user's access.
pub(crate) async fn user_access_projects(
    connection: &mut PgConnection,
    org: &OrgId,
    caller: &PrincipalId,
    request: &UserAccessRequest,
    org_admin: bool,
    page: &ListPage,
) -> Result<Vec<UserAccessProject>, sqlx::Error> {
    let projects = sqlx::query_as::<_, UserAccessRow>(
        "WITH projects AS (
             SELECT p.id, p.active FROM registry.project p
             WHERE p.org = $1 AND ($4::text IS NULL OR p.id = $4)
               AND ($3 OR identity.is_project_admin($2, p.org, p.id))
               AND ($5::text IS NULL OR p.id > $5)
             ORDER BY p.id LIMIT $6
         )
         SELECT p.id AS project, p.active, identity.is_project_admin($7, $1, p.id) AS project_admin,
                COALESCE((SELECT jsonb_agg(jsonb_build_object(
                    'name', d.env, 'state', CASE WHEN e.active THEN 'active' ELSE 'inactive' END,
                    'member', identity.has_project_access($7, d.org, d.env, d.project)
                ) ORDER BY d.env)
                FROM registry.project_env d JOIN registry.env e USING (org, env)
                WHERE d.org = $1 AND d.project = p.id AND d.active AND p.active), '[]'::jsonb) AS envs
         FROM projects p ORDER BY p.id",
    )
    .bind(org.as_str())
    .bind(Uuid::from(*caller))
    .bind(org_admin)
    .bind(request.project.as_ref().map(ProjectId::as_str))
    .bind(page.after(0))
    .bind(page.read_limit())
    .bind(Uuid::from(request.principal_id))
    .fetch_all(connection)
    .await?;
    Ok(projects
        .into_iter()
        .map(|row| UserAccessProject {
            project: row.project,
            state: if row.active {
                EnvListResultEnvState::Active
            } else {
                EnvListResultEnvState::Inactive
            },
            project_admin: row.project_admin,
            envs: row.envs.0,
        })
        .collect())
}

/// The admission value a status command writes to one project database.
#[derive(Debug)]
pub(crate) struct StatusMirror {
    pub(crate) project: ProjectId,
    pub(crate) env: EnvName,
    pub(crate) active: bool,
    pub(crate) instance: InstanceSuffix,
}

/// Read the platform domain as stored, including an unset value.
///
/// # Errors
/// Returns an error if the registry metadata row cannot be read.
pub(crate) async fn platform_domain(
    connection: &mut PgConnection,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(wamn_identity::identity::app::service::PLATFORM_DOMAIN_SQL)
        .fetch_one(connection)
        .await
}

/// Read effective admission for active deployments in the selected project or env.
pub(crate) async fn status_mirrors(
    connection: &mut PgConnection,
    org: &OrgId,
    project: Option<&ProjectId>,
    env: Option<&EnvName>,
) -> Result<Vec<StatusMirror>, sqlx::Error> {
    sqlx::query_as::<_, (String, String, bool, String)>(
        "SELECT d.project, d.env, p.active AND e.active, d.instance_suffix
         FROM registry.project_env d
         JOIN registry.project p ON p.org=d.org AND p.id=d.project
         JOIN registry.env e ON e.org=d.org AND e.env=d.env
         WHERE d.org=$1 AND d.active AND ($2::text IS NULL OR d.project=$2)
           AND ($3::text IS NULL OR d.env=$3)
         ORDER BY d.env, d.project",
    )
    .bind(org.as_str())
    .bind(project.map(ProjectId::as_str))
    .bind(env.map(EnvName::as_str))
    .fetch_all(connection)
    .await?
    .into_iter()
    .map(|(project, env, active, instance)| {
        Ok(StatusMirror {
            project: wamn_postgres::decode_text(project, 0)?,
            env: wamn_postgres::decode_text(env, 1)?,
            instance: wamn_postgres::decode_text(instance, 3)?,
            active,
        })
    })
    .collect()
}

/// List the active database generations for an organization.
///
/// # Errors
/// Returns an error if the query fails or a stored name cannot be decoded.
pub(crate) async fn project_deployments(
    pool: &PgPool,
    org: &OrgId,
) -> Result<Vec<(Triple, InstanceSuffix)>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (String, String, String)>(
        "SELECT project, env, instance_suffix FROM registry.project_env WHERE org=$1 AND active ORDER BY project, env",
    )
    .bind(org.as_str())
    .fetch_all(pool)
    .await?;
    deployment_coordinates(org, rows)
}

/// List active project databases with applied configuration.
pub(crate) async fn configured_project_deployments(
    pool: &PgPool,
    org: &OrgId,
) -> Result<Vec<(Triple, InstanceSuffix)>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (String, String, String)>(
        "SELECT project, env, instance_suffix FROM registry.project_env
         WHERE org=$1 AND active AND schema_mode IS NOT NULL ORDER BY project, env",
    )
    .bind(org.as_str())
    .fetch_all(pool)
    .await?;
    deployment_coordinates(org, rows)
}

fn deployment_coordinates(
    org: &OrgId,
    rows: Vec<(String, String, String)>,
) -> Result<Vec<(Triple, InstanceSuffix)>, sqlx::Error> {
    rows.into_iter()
        .map(|(project, env, instance)| {
            let project = wamn_postgres::decode_text(project, 0)?;
            let env = wamn_postgres::decode_text(env, 1)?;
            let instance = wamn_postgres::decode_text(instance, 2)?;
            Ok((Triple::new(org.clone(), env, project), instance))
        })
        .collect()
}

/// Count memberships in a project environment under the current transaction identity.
///
/// # Errors
/// Returns an error if the count cannot be read.
pub(crate) async fn membership_count(
    connection: &mut PgConnection,
    org: &OrgId,
    project: &ProjectId,
    env: &EnvName,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*)::int4 FROM identity.project_env_membership m \
         JOIN registry.project_env p USING (org, env, project) \
         WHERE m.org = $1 AND m.project = $2 AND m.env = $3 AND p.active",
    )
    .bind(org.as_str())
    .bind(project.as_str())
    .bind(env.as_str())
    .fetch_one(connection)
    .await
}

/// Count users with an active application role, and count active roles.
///
/// # Errors
/// Returns an error if either count cannot be read.
pub(crate) async fn app_counts(connection: &mut PgConnection) -> Result<(i32, i32), sqlx::Error> {
    sqlx::query_as(
        "SELECT \
         (SELECT count(*)::int4 FROM platform.\"user\" u \
          WHERE u.type = 'user' AND EXISTS \
            (SELECT 1 FROM platform.user_role r JOIN platform.role a ON a.name = r.role_name \
             WHERE r.user_id = u.id AND a.active)), \
         (SELECT count(*)::int4 FROM platform.role WHERE active)",
    )
    .fetch_one(connection)
    .await
}

/// Change the project flag within the caller's org-admin transaction.
pub(crate) async fn set_project_status(
    connection: &mut PgConnection,
    org: &OrgId,
    project: &ProjectId,
    active: bool,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("UPDATE registry.project SET active=$3 WHERE org=$1 AND id=$2")
        .bind(org.as_str())
        .bind(project.as_str())
        .bind(active)
        .execute(connection)
        .await?;
    Ok(result.rows_affected() != 0)
}

/// Read the current principal state after acquiring any required principal lock.
///
/// # Errors
/// Returns an error if the principal row cannot be read.
pub(crate) async fn principal_active(
    connection: &mut PgConnection,
    principal: &PrincipalId,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT active FROM identity.principal WHERE id = $1")
        .bind(Uuid::from(*principal))
        .fetch_one(connection)
        .await
}

/// Check that the current database login is registered for the organization.
///
/// # Errors
/// Returns an error if the login check cannot be read.
pub(crate) async fn login_matches_org(
    connection: &mut PgConnection,
    org: &OrgId,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT COALESCE(registry.login_org() = $1, false)")
        .bind(org.as_str())
        .fetch_one(connection)
        .await
}

/// Serialize first-owner requests across control processes for this organization.
///
/// # Errors
/// Returns an error if the transaction lock cannot be acquired.
pub(crate) async fn lock_first_owner(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: &OrgId,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("wamn:first-owner:{org}"))
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

/// Read the owner role status and the transaction actor.
///
/// # Errors
/// Returns an error if the role rows cannot be read.
pub(crate) async fn org_role_holders(
    connection: &mut PgConnection,
    org: &OrgId,
    role: &str,
    email: &str,
) -> Result<(bool, bool, Uuid), sqlx::Error> {
    sqlx::query_as(
        "SELECT count(*) > 0, COALESCE(bool_or(p.email = $3), false),
                wamn_authority.current_principal_id()
           FROM identity.org_role r LEFT JOIN identity.principal p ON p.id = r.principal_id
          WHERE r.org = $1 AND r.role = $2",
    )
    .bind(org.as_str())
    .bind(role)
    .bind(email)
    .fetch_one(connection)
    .await
}

/// Prune transaction identities and set the five-second statement timeout for this transaction.
///
/// # Errors
/// Returns an error if either database statement fails.
pub(crate) async fn prune_transaction_identities(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<(), sqlx::Error> {
    sqlx::raw_sql("SET LOCAL statement_timeout = '5s'")
        .execute(&mut **transaction)
        .await?;
    sqlx::query("SELECT platform.prune_tx_identity()")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}
