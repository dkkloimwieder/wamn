//! Postgres application administration under the caller's transaction.

use super::{AdministrationError, AppTarget, AppUserRow, PermissionGrantOutcome};
use crate::identity_error::{IdentityError, IdentityErrorType};
use sqlx::{PgConnection, Row as _};
use uuid::Uuid;
use wamn_identity_protocol::{ADMIN_ROLE, PrincipalId};
use wamn_routes::host_wire::AppUserLookupResultUser;

use crate::identity_error::database_error;

/// Whether the project database has its schema's platform seed rows.
const PLATFORM_ROWS_SQL: &str =
    "SELECT EXISTS (SELECT FROM platform.\"user\" WHERE type = 'platform')";

const ROLE_SQL: &str = "INSERT INTO platform.role (name) VALUES ($1) \
    ON CONFLICT (name) DO NOTHING";

const USER_ROLE_SQL: &str = "INSERT INTO platform.user_role (user_id, role_name) \
    VALUES ($1, $2) ON CONFLICT DO NOTHING";

const DROP_USER_ROLE_SQL: &str = "DELETE FROM platform.user_role \
    WHERE user_id = $1 AND role_name = $2";

/// The project database admission mirror. No row means active.
const ENV_STATUS_ROW_SQL: &str = "INSERT INTO platform.env \
    (active, version) VALUES ($1, $2) \
    ON CONFLICT (id) DO UPDATE SET active = EXCLUDED.active, version = EXCLUDED.version \
    WHERE platform.env.version < EXCLUDED.version";

/// Refuse a project database without platform rows. The database is the org
/// boundary, so its rows name no project: the caller derives the project of
/// the environment from its triple (`project_env_key`).
pub async fn require_platform_rows(client: &mut sqlx::PgConnection) -> Result<(), IdentityError> {
    let present: bool = sqlx::query(PLATFORM_ROWS_SQL)
        .fetch_one(&mut *client)
        .await
        .map_err(|error| database_error(&error))?
        .get(0);
    if present {
        Ok(())
    } else {
        Err(IdentityError::new(
            IdentityErrorType::NotFound,
            "the project database has no platform rows. Run `wamn env apply` first",
        ))
    }
}

/// Write the combined project and env status that the host reads for admission.
pub async fn write_env_status(
    client: &mut sqlx::PgConnection,
    active: bool,
    version: i64,
) -> Result<(), IdentityError> {
    sqlx::query(ENV_STATUS_ROW_SQL)
        .bind(active)
        .bind(version)
        .execute(&mut *client)
        .await
        .map(|result| result.rows_affected())
        .map_err(|error| database_error(&error))?;
    Ok(())
}

const ROLE_EXISTS_SQL: &str = "SELECT 1 FROM platform.role WHERE name = $1";

const LOCK_ACTIVE_ROLE_SQL: &str =
    "SELECT 1 FROM platform.role WHERE name = $1 AND active FOR SHARE";

const SET_ROLE_ACTIVE_SQL: &str = "UPDATE platform.role SET active = $2 \
    WHERE name = $1 AND active <> $2";

const PERMISSION_SQL: &str = "INSERT INTO platform.permission \
    (role_name, permission) VALUES ($1, $2) \
    ON CONFLICT DO NOTHING";

const DROP_PERMISSION_SQL: &str = "DELETE FROM platform.permission \
    WHERE role_name = $1 AND permission = $2";

const LOCK_GRANT_RECIPIENT_SQL: &str = "SELECT 1 FROM platform.\"user\" \
    WHERE id = $1 AND (type = 'service' OR (type = 'user' AND active)) FOR SHARE";

const USER_LIST_SQL: &str = "SELECT u.id, u.email, u.display_name, \
    COALESCE(array_agg(r.role_name ORDER BY r.role_name) \
             FILTER (WHERE r.role_name IS NOT NULL), '{}') \
    FROM platform.\"user\" u \
    LEFT JOIN (platform.user_role r JOIN platform.role a ON a.name = r.role_name AND a.active) \
        ON r.user_id = u.id \
    WHERE u.type = 'user' AND u.active \
    GROUP BY u.id, u.email, u.display_name ORDER BY u.email, u.id";

const USER_LOOKUP_SQL: &str =
    "SELECT id, type, email, display_name, active FROM platform.\"user\" ORDER BY email, id";

const ROLE_LIST_SQL: &str = "SELECT name FROM platform.role WHERE active ORDER BY name";

const PERMISSION_LIST_SQL: &str = "SELECT permission FROM platform.permission \
    WHERE role_name = $1 ORDER BY permission";

/// The application users eligible to hold roles, by email.
pub async fn app_users(
    client: &mut sqlx::PgConnection,
) -> Result<Vec<AppUserRow>, AdministrationError> {
    sqlx::query(USER_LIST_SQL)
        .fetch_all(&mut *client)
        .await
        .map_err(|error| database_error(&error))?
        .iter()
        .map(|row| {
            Ok(AppUserRow {
                id: PrincipalId::from(
                    row.try_get::<Uuid, _>(0)
                        .map_err(|error| database_error(&error))?,
                ),
                email: row.get(1),
                display_name: row.get(2),
                roles: row.get(3),
            })
        })
        .collect()
}

/// Read every project user, including inactive users and service principals.
///
/// # Errors
///
/// Returns the database error if the lookup fails.
pub async fn user_lookup(
    client: &mut PgConnection,
) -> Result<Vec<AppUserLookupResultUser>, IdentityError> {
    let rows: Vec<(Uuid, String, String, Option<String>, bool)> = sqlx::query_as(USER_LOOKUP_SQL)
        .fetch_all(client)
        .await
        .map_err(|error| database_error(&error))?;
    Ok(rows
        .into_iter()
        .map(
            |(id, type_, email, display_name, active)| AppUserLookupResultUser {
                id,
                type_,
                email,
                display_name,
                active,
            },
        )
        .collect())
}

/// The active role names of the database, `admin` included.
pub async fn role_names(
    client: &mut sqlx::PgConnection,
) -> Result<Vec<String>, AdministrationError> {
    Ok(sqlx::query(ROLE_LIST_SQL)
        .fetch_all(&mut *client)
        .await
        .map_err(|error| database_error(&error))?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

pub(super) async fn set_role_active(
    client: &mut PgConnection,
    role: &str,
    active: bool,
) -> Result<bool, IdentityError> {
    let updated = sqlx::query(SET_ROLE_ACTIVE_SQL)
        .bind(role)
        .bind(active)
        .execute(client)
        .await
        .map_err(|error| database_error(&error))?;
    Ok(updated.rows_affected() == 1)
}

pub(super) async fn role_exists(
    client: &mut PgConnection,
    role: &str,
) -> Result<bool, IdentityError> {
    Ok(sqlx::query(ROLE_EXISTS_SQL)
        .bind(role)
        .fetch_optional(client)
        .await
        .map_err(|error| database_error(&error))?
        .is_some())
}

pub(super) async fn lock_active_role(
    client: &mut PgConnection,
    role: &str,
) -> Result<bool, IdentityError> {
    Ok(sqlx::query(LOCK_ACTIVE_ROLE_SQL)
        .bind(role)
        .fetch_optional(client)
        .await
        .map_err(|error| database_error(&error))?
        .is_some())
}

pub(super) async fn lock_grant_recipient(
    client: &mut PgConnection,
    user_id: &PrincipalId,
) -> Result<bool, IdentityError> {
    Ok(sqlx::query(LOCK_GRANT_RECIPIENT_SQL)
        .bind(Uuid::from(*user_id))
        .fetch_optional(client)
        .await
        .map_err(|error| database_error(&error))?
        .is_some())
}

pub(super) async fn is_admin(
    client: &mut PgConnection,
    actor: &PrincipalId,
) -> Result<bool, IdentityError> {
    Ok(sqlx::query(
        "SELECT EXISTS (SELECT 1 FROM platform.user_role r \
         JOIN platform.role a ON a.name = r.role_name AND a.active \
         WHERE r.user_id = $1 AND r.role_name = 'admin')",
    )
    .bind(Uuid::from(*actor))
    .fetch_one(client)
    .await
    .map_err(|error| database_error(&error))?
    .get(0))
}

pub(super) async fn holds_permission(
    client: &mut PgConnection,
    actor: &PrincipalId,
    reference: &str,
) -> Result<bool, IdentityError> {
    Ok(sqlx::query(
        "SELECT EXISTS (SELECT 1 FROM platform.user_role r \
         JOIN platform.role a ON a.name = r.role_name AND a.active \
         JOIN platform.permission p ON p.role_name = r.role_name \
         WHERE r.user_id = $1 AND p.permission = $2)",
    )
    .bind(Uuid::from(*actor))
    .bind(reference)
    .fetch_one(client)
    .await
    .map_err(|error| database_error(&error))?
    .get(0))
}

pub(super) async fn permissions(
    client: &mut PgConnection,
    role: &str,
) -> Result<Vec<String>, IdentityError> {
    Ok(sqlx::query(PERMISSION_LIST_SQL)
        .bind(role)
        .fetch_all(client)
        .await
        .map_err(|error| database_error(&error))?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

pub(super) async fn insert_permission(
    client: &mut PgConnection,
    role: &str,
    reference: &str,
) -> Result<PermissionGrantOutcome, IdentityError> {
    let result = sqlx::query(PERMISSION_SQL)
        .bind(role)
        .bind(reference)
        .execute(client)
        .await
        .map_err(|error| database_error(&error))?;
    Ok(PermissionGrantOutcome {
        rows_added: result.rows_affected(),
    })
}

pub(super) async fn remove_permission(
    client: &mut PgConnection,
    role: &str,
    reference: &str,
) -> Result<bool, IdentityError> {
    let result = sqlx::query(DROP_PERMISSION_SQL)
        .bind(role)
        .bind(reference)
        .execute(client)
        .await
        .map_err(|error| database_error(&error))?;
    Ok(result.rows_affected() != 0)
}

pub(super) async fn insert_role(
    client: &mut PgConnection,
    role: &str,
) -> Result<bool, IdentityError> {
    let written = sqlx::query(ROLE_SQL)
        .bind(role)
        .execute(client)
        .await
        .map_err(|error| database_error(&error))?;
    Ok(written.rows_affected() == 1)
}

/// Give the existing role `role` to the user `user_id`. A second grant
/// changes nothing.
pub(super) async fn assign_role(
    client: &mut sqlx::PgConnection,
    user_id: &wamn_identity_protocol::PrincipalId,
    role: &str,
) -> Result<bool, IdentityError> {
    let written = sqlx::query(USER_ROLE_SQL)
        .bind(Uuid::from(*user_id))
        .bind(role)
        .execute(&mut *client)
        .await
        .map(|result| result.rows_affected())
        .map_err(|error| database_error(&error))?;
    Ok(written == 1)
}

/// Take the role `role` from the user `user_id`. A revoke of a role the user
/// does not hold changes nothing.
pub(super) async fn unassign_role(
    client: &mut sqlx::PgConnection,
    user_id: &wamn_identity_protocol::PrincipalId,
    role: &str,
) -> Result<bool, IdentityError> {
    let removed = sqlx::query(DROP_USER_ROLE_SQL)
        .bind(Uuid::from(*user_id))
        .bind(role)
        .execute(&mut *client)
        .await
        .map(|result| result.rows_affected())
        .map_err(|error| database_error(&error))?;
    Ok(removed == 1)
}

/// System authority used to project an active user into a project database.
#[derive(Debug)]
pub struct ProjectAuthority {
    pub email: String,
    pub display_name: String,
    pub admin: bool,
}

/// The authority read and its version from one system snapshot.
#[derive(Debug)]
pub struct VersionedProjectAuthority {
    pub version: i64,
    pub loss_version: Option<i64>,
    pub authority: Option<ProjectAuthority>,
}

/// Read retained grants for projection, including grants in an inactive project.
/// The caller locks membership before this read.
pub async fn read_project_authority(
    system: &mut PgConnection,
    coordinate: AppTarget<'_>,
    principal: &PrincipalId,
) -> Result<VersionedProjectAuthority, IdentityError> {
    let row = sqlx::query(
        "SELECT COALESCE(v.version, 0), p.email, p.display_name,
                identity.project_admin_grant(p.id,$2,$4,$3), loss.version
         FROM (SELECT $1::uuid AS id) requested
         LEFT JOIN identity.project_authority_version v ON v.principal_id=requested.id AND v.org=$2
         LEFT JOIN identity.project_access_loss loss ON loss.principal_id=requested.id
              AND loss.org=$2 AND loss.project=$3 AND loss.env=$4
         LEFT JOIN identity.principal p ON p.id=requested.id AND p.type='user' AND p.active
              AND identity.project_access_grant(p.id,$2,$4,$3)",
    )
    .bind(Uuid::from(*principal))
    .bind(coordinate.org.as_str())
    .bind(coordinate.project.as_str())
    .bind(coordinate.env.as_str())
    .fetch_one(system)
    .await
    .map_err(|error| database_error(&error))?;
    Ok(VersionedProjectAuthority {
        version: row.get(0),
        loss_version: row.get(4),
        authority: row
            .get::<Option<String>, _>(1)
            .map(|email| ProjectAuthority {
                email,
                display_name: row.get(2),
                admin: row.get(3),
            }),
    })
}

/// Mirror the system administrator decision in the project transaction.
pub async fn project_administration(
    target: &mut PgConnection,
    principal: &PrincipalId,
    admin: bool,
) -> Result<(), IdentityError> {
    if admin {
        insert_role(target, ADMIN_ROLE).await?;
        assign_role(target, principal, ADMIN_ROLE).await?;
    } else {
        unassign_role(target, principal, ADMIN_ROLE).await?;
    }
    Ok(())
}
