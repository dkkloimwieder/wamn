//! Service principals and PAT administration in a project database.

use crate::principal::{canonical_subject, require_display_name};
use crate::service::{ServiceError, ServiceErrorType};
use sqlx::FromRow as _;
use sqlx::types::Uuid;
use std::time::Duration;
use wamn_identity_protocol::records::PatRecord;
use wamn_identity_protocol::{
    PrincipalId, pat_prefix::PatPrefix, secret::PatToken, wire::PatResponse,
};
use wamn_registry::platform_domain::PlatformDomain;

/// The platform domain used in service principal email addresses.
pub const PLATFORM_DOMAIN_SQL: &str = "SELECT platform_domain FROM registry.meta";

const MAX_PAT_TTL: Duration = Duration::from_hours(365 * 24);

/// Read the platform domain from the system database.
pub async fn platform_domain(
    system: &mut sqlx::PgConnection,
) -> Result<PlatformDomain, ServiceError> {
    sqlx::query_scalar::<_, Option<String>>(PLATFORM_DOMAIN_SQL)
        .fetch_one(system)
        .await
        .and_then(|domain| {
            domain
                .map(|domain| wamn_postgres::decode_text(domain, 0))
                .transpose()
        })
        .map_err(|source| ServiceError::database("read the platform domain", source))?
        .ok_or_else(|| {
            ServiceError::refusal(
                ServiceErrorType::DomainUnset,
                "platform-domain-unset: service principals need the platform domain",
            )
        })
}

/// Resolve an active project service by its local subject.
pub async fn active_service(
    project: &mut sqlx::PgConnection,
    subject: &str,
) -> Result<Option<PrincipalId>, ServiceError> {
    sqlx::query_scalar::<_, Uuid>(
        r#"SELECT id FROM platform."user"
           WHERE issuer='wamn' AND sub=$1 AND type='service' AND active
           FOR UPDATE"#,
    )
    .bind(subject)
    .fetch_optional(project)
    .await
    .map(|id| id.map(PrincipalId::from))
    .map_err(|source| {
        ServiceError::database("resolve the active project service principal", source)
    })
}

/// Write a project service principal, reusing its active row on a retry.
pub async fn write_service(
    project: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    domain: &PlatformDomain,
    subject: &str,
    display_name: &str,
) -> Result<PrincipalId, ServiceError> {
    let subject = canonical_subject(subject)
        .ok()
        .filter(|subject| !subject.contains('@'))
        .ok_or_else(|| {
            ServiceError::refusal(
                ServiceErrorType::InvalidInput("subject"),
                "invalid service subject",
            )
        })?;
    let display_name = require_display_name(display_name)
        .ok()
        .filter(|display_name| !display_name.starts_with("wamn:"))
        .ok_or_else(|| {
            ServiceError::refusal(
                ServiceErrorType::InvalidInput("display_name"),
                "invalid service display name",
            )
        })?;
    let id = sqlx::query_scalar::<_, Uuid>(
        r#"INSERT INTO platform."user" (id, issuer, sub, type, email, display_name)
           VALUES (uuidv7(), 'wamn', $1, 'service', $2, $3)
           ON CONFLICT (issuer, sub) DO NOTHING RETURNING id"#,
    )
    .bind(&subject)
    .bind(format!("{subject}@{domain}"))
    .bind(display_name)
    .fetch_optional(&mut **project)
    .await
    .map_err(|source| ServiceError::database("write the project service principal", source))?;
    match id {
        Some(id) => Ok(PrincipalId::from(id)),
        None => active_service(project, &subject).await?.ok_or_else(|| {
            ServiceError::refusal(
                ServiceErrorType::NotFound("subject"),
                "project service principal is disabled or unavailable",
            )
        }),
    }
}

/// Disable a device by subject, including retries after identity was unavailable.
pub async fn disable_by_subject(
    project: &mut sqlx::PgConnection,
    subject: &str,
) -> Result<PrincipalId, ServiceError> {
    let (id, active) = sqlx::query_as::<_, (Uuid, bool)>(
        r#"SELECT id, active FROM platform."user"
           WHERE issuer='wamn' AND sub=$1 AND type='service' FOR UPDATE"#,
    )
    .bind(subject)
    .fetch_optional(&mut *project)
    .await
    .map_err(|source| ServiceError::database("resolve project service", source))?
    .ok_or_else(|| ServiceError::refusal(ServiceErrorType::NotFound("name"), "unknown device"))?;
    if active {
        disable(project, &id.into()).await?;
    }
    Ok(id.into())
}

/// Disable a project service, retaining its PAT metadata.
pub async fn disable(
    project: &mut sqlx::PgConnection,
    principal: &PrincipalId,
) -> Result<(), ServiceError> {
    sqlx::query_scalar(
        r#"UPDATE platform."user" SET active=false
           WHERE id=$1 AND issuer='wamn' AND type='service' RETURNING id"#,
    )
    .bind(Uuid::from(*principal))
    .fetch_optional(project)
    .await
    .map_err(|source| ServiceError::database("disable the project service principal", source))?
    .map(|_: Uuid| ())
    .ok_or_else(|| {
        ServiceError::refusal(
            ServiceErrorType::NotFound("principal_id"),
            "project service principal does not exist",
        )
    })
}

/// Write the service principal of a new connection.
pub async fn write_connection_service(
    domain: &PlatformDomain,
    project: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    subject: &str,
    display_name: &str,
) -> Result<PrincipalId, ServiceError> {
    write_service(project, domain, subject, display_name).await
}

/// Issue a token for an active service in the current project transaction.
pub async fn issue(
    project: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &PrincipalId,
    label: &str,
    lifetime: Duration,
) -> Result<PatResponse, ServiceError> {
    let label = label.trim();
    if label.is_empty() || label.len() > 200 {
        return Err(ServiceError::refusal(
            ServiceErrorType::InvalidInput("label"),
            "invalid PAT label",
        ));
    }
    if lifetime.as_secs() == 0 || lifetime > MAX_PAT_TTL {
        return Err(ServiceError::refusal(
            ServiceErrorType::InvalidInput("lifetime_seconds"),
            "invalid PAT lifetime",
        ));
    }
    let token = PatToken::generate().map_err(|source| {
        ServiceError::with_source(
            ServiceErrorType::Entropy,
            "generate the project PAT",
            source,
        )
    })?;
    let (created_at, expires_at) = sqlx::query_as(
        r#"INSERT INTO platform.pat (user_id, prefix, hash, label, expires_at)
           SELECT id, $2, $3, $4, now() + ($5::bigint * interval '1 second')
           FROM platform."user"
           WHERE id=$1 AND issuer='wamn' AND type='service' AND active
           FOR UPDATE
           RETURNING to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"'),
                     to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')"#,
    )
    .bind(Uuid::from(*principal))
    .bind(token.lookup().to_string())
    .bind(token.digest().to_string())
    .bind(label)
    .bind(lifetime.as_secs().cast_signed())
    .fetch_optional(&mut **project)
    .await
    .map_err(|source| ServiceError::database("store the project PAT", source))?
    .ok_or_else(|| {
        ServiceError::refusal(
            ServiceErrorType::NotFound("principal_id"),
            "project service principal does not exist or is disabled",
        )
    })?;
    let token_prefix = *token.lookup();
    let mut token = token.into_secret();
    Ok(PatResponse {
        token_prefix,
        token: std::mem::take(&mut *token),
        principal_id: *principal,
        created_at,
        expires_at,
    })
}

#[derive(sqlx::FromRow)]
struct PatRow {
    id: Uuid,
    token_prefix: String,
    label: String,
    created_at: String,
    expires_at: String,
    revoked_at: Option<String>,
}

impl PatRow {
    fn into_record(self) -> Result<PatRecord, sqlx::Error> {
        let Self {
            id,
            token_prefix,
            label,
            created_at,
            expires_at,
            revoked_at,
        } = self;
        let token_prefix =
            PatPrefix::try_from(token_prefix).map_err(|source| sqlx::Error::ColumnDecode {
                index: "token_prefix".into(),
                source: Box::new(source),
            })?;
        Ok(PatRecord::new(
            id,
            token_prefix,
            label,
            created_at,
            expires_at,
            revoked_at,
        ))
    }
}

/// List token metadata, newest first.
pub async fn list(
    project: &mut sqlx::PgConnection,
    principal: &PrincipalId,
) -> Result<Vec<PatRecord>, ServiceError> {
    sqlx::query(
        r#"SELECT p.id, p.prefix AS token_prefix, p.label,
                  to_char(p.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS created_at,
                  to_char(p.expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS expires_at,
                  to_char(p.revoked_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS revoked_at
           FROM platform.pat p JOIN platform."user" u ON p.user_id=u.id
           WHERE u.id=$1 AND u.issuer='wamn' AND u.type='service'
           ORDER BY p.created_at DESC, p.id"#,
    )
    .bind(Uuid::from(*principal))
    .try_map(|row| PatRow::from_row(&row)?.into_record())
    .fetch_all(project)
    .await
    .map_err(|source| ServiceError::database("list the project's service PATs", source))
}

/// Retire earlier tokens before issuing the replacement in the same transaction.
pub(crate) async fn revoke_all(
    project: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &PrincipalId,
) -> Result<(), ServiceError> {
    sqlx::query("UPDATE platform.pat SET revoked_at=now() WHERE user_id=$1 AND revoked_at IS NULL")
        .bind(Uuid::from(*principal))
        .execute(&mut **project)
        .await
        .map_err(|source| ServiceError::database("revoke earlier project PATs", source))?;
    Ok(())
}

/// Revoke a token in this project database, retaining the first revocation stamp.
pub async fn revoke(
    project: &mut sqlx::PgConnection,
    prefix: &PatPrefix,
) -> Result<(), ServiceError> {
    sqlx::query_scalar(
        r#"UPDATE platform.pat p SET revoked_at=COALESCE(p.revoked_at, now())
           FROM platform."user" u
           WHERE p.prefix=$1 AND p.user_id=u.id AND u.issuer='wamn' AND u.type='service'
           RETURNING p.id"#,
    )
    .bind(prefix.to_string())
    .fetch_optional(project)
    .await
    .map_err(|source| ServiceError::database("revoke the project PAT", source))?
    .map(|_: sqlx::types::Uuid| ())
    .ok_or_else(|| {
        ServiceError::refusal(
            ServiceErrorType::NotFound("token_prefix"),
            "project PAT does not exist",
        )
    })
}
