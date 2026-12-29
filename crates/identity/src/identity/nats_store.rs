//! Row-bound encrypted NKey seeds and the environment account's claim revision.
//! The account's session lock spans SQL changes and resolver publication.

use std::{collections::BTreeMap, num::NonZeroU32};

use nkeys::{KeyPair, KeyPairType};
use serde::{Deserialize, Serialize};
use sqlx::{Connection as _, PgConnection, Postgres, Transaction};
use wamn_envelope::encryption::{Encrypted, Envelope};
use wamn_registry::{EnvName, OrgId, ProjectId};
use zeroize::Zeroizing;

use crate::nats::{
    AccountRevision, Authority, EnvLimits, Error, Key, Limits, env_limits, per_member_disk_bytes,
};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Scope<'a> {
    pub org: Option<&'a str>,
    pub env: Option<&'a str>,
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
struct StoredKey {
    private_key_envelope: Vec<u8>,
    public_key: String,
    issued_at: i64,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct ClaimLimits {
    #[serde(flatten)]
    pub(super) committed: Limits,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) pending: Option<Limits>,
}

impl ClaimLimits {
    pub(super) fn current(&self, observed: Option<&AccountRevision>) -> Limits {
        let baseline = self.committed.max(self.pending.unwrap_or(self.committed));
        observed.map_or(baseline, |revision| baseline.max(revision.limits()))
    }
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
struct StoredEnv {
    #[sqlx(flatten)]
    key: StoredKey,
    project_count: i32,
    claim_limits: sqlx::types::Json<ClaimLimits>,
    reserved_disk_bytes: i64,
    published: bool,
}

enum PreparedEnv {
    Existing {
        account: StoredEnv,
        resolver_revision: Option<AccountRevision>,
    },
    New {
        public_key: String,
        packed: Vec<u8>,
    },
}

pub(super) fn database_error(source: sqlx::Error) -> Error {
    Error::new("access NATS key storage", source)
}

async fn lock(tx: &mut Transaction<'_, Postgres>, scope: &str) -> Result<(), Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 1376598821))")
        .bind(scope)
        .execute(&mut **tx)
        .await
        .map_err(database_error)?;
    bind_actor(tx).await
}

async fn bind_actor(tx: &mut Transaction<'_, Postgres>) -> Result<(), Error> {
    super::session_keys::bind_identity_service(tx)
        .await
        .map_err(|source| Error::new("bind NATS key storage authority", source))
}

pub(super) async fn with_env_lock<T>(
    mut client: PgConnection,
    issuer: &str,
    (org, env): (&OrgId, &EnvName),
    work: impl AsyncFnOnce(&mut PgConnection) -> Result<T, Error>,
) -> Result<T, Error> {
    // This direct connection is owned here. Cancellation or a failed unlock
    // drops the socket, so the session can never be reused with a held lock.
    sqlx::query("SET lock_timeout = '10s'")
        .execute(&mut client)
        .await
        .map_err(database_error)?;
    let key: i64 = sqlx::query_scalar(
        "SELECT hashtextextended(
            jsonb_build_array('wamn-nats-env', $1::text, $2::text, $3::text)::text, 1376598821)",
    )
    .bind(issuer)
    .bind(org.as_str())
    .bind(env.as_str())
    .fetch_one(&mut client)
    .await
    .map_err(database_error)?;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(key)
        .execute(&mut client)
        .await
        .map_err(|source| Error::new("lock NATS environment account", source))?;

    let result = work(&mut client).await;
    let unlocked: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
        .bind(key)
        .fetch_one(&mut client)
        .await
        .map_err(|source| Error::new("unlock NATS environment account", source))?;
    if !unlocked {
        return Err(Error::new(
            "unlock NATS environment account",
            std::io::Error::other("the session no longer holds the lock"),
        ));
    }
    result
}

pub(super) async fn platform_key(
    client: &mut PgConnection,
    envelope: &Envelope,
    issuer: &str,
    key_name: &str,
    key_type: KeyPairType,
) -> Result<Key, Error> {
    let scope = Scope::default();
    let context = nats_key_context(issuer, key_name, scope);
    if let Some(row) = read(client, issuer, key_name, scope).await? {
        return open(envelope, &row, &context).await;
    }
    let pair = KeyPair::new(key_type);
    let packed = seal(envelope, &pair, &context).await?;
    let mut tx = client.begin().await.map_err(database_error)?;
    bind_actor(&mut tx).await?;
    let issued_at = sqlx::query_scalar(
        "INSERT INTO identity.nats_key
            (issuer, key_type, public_key, private_key_envelope)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (issuer, key_type, org, env) DO NOTHING RETURNING issued_at",
    )
    .bind(issuer)
    .bind(key_name)
    .bind(pair.public_key())
    .bind(packed)
    .fetch_optional(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    if let Some(issued_at) = issued_at {
        return Ok(Key { pair, issued_at });
    }
    let row = read(client, issuer, key_name, scope)
        .await?
        .ok_or_else(|| database_error(sqlx::Error::RowNotFound))?;
    open(envelope, &row, &context).await
}

const ENV_LIMITS: &str = "nats_connections AS connections, nats_consumers AS consumers,
    nats_subscriptions AS subscriptions, nats_payload_bytes AS payload_bytes,
    nats_streams_per_project AS streams_per_project, nats_disk_bytes_per_project AS disk_bytes_per_project";

const USER_NEEDS_REVOCATION: &str = "u.revoked_at IS NULL AND (NOT e.active OR EXISTS (
    SELECT FROM registry.project_env d JOIN registry.project p ON p.org = d.org AND p.id = d.project
    WHERE (d.org, d.env, d.project) = (u.org, u.env, u.project)
      AND (NOT p.active OR d.instance_suffix <> u.instance_suffix
        OR (NOT d.active AND (u.device IS NOT NULL OR d.applied->>'nats_public_key' IS DISTINCT FROM u.public_key)))
))";

pub(super) async fn accounts_to_refresh(
    client: &mut PgConnection,
    issuer: &str,
    scope: Option<(&OrgId, &EnvName)>,
    nats_members: Option<NonZeroU32>,
) -> Result<Vec<(String, String)>, Error> {
    #[derive(sqlx::FromRow)]
    struct Candidate {
        org: String,
        env: String,
        project_count: i32,
        claim_limits: sqlx::types::Json<ClaimLimits>,
        reserved_disk_bytes: i64,
        published: bool,
        active: bool,
        needs_revocation: bool,
        #[sqlx(flatten)]
        desired: EnvLimits,
    }

    let (org, env) = scope.unzip();
    let rows = sqlx::query_as::<_, Candidate>(sqlx::AssertSqlSafe(format!(
        "SELECT e.org, e.env, k.project_count, k.claim_limits, k.reserved_disk_bytes,
                k.published, e.active, {ENV_LIMITS},
                EXISTS (
                    SELECT FROM identity.nats_user u
                    WHERE u.issuer = k.issuer AND u.org = k.org AND u.env = k.env
                      AND {USER_NEEDS_REVOCATION}
                ) AS needs_revocation
         FROM registry.env e JOIN identity.nats_key k USING (org, env)
         WHERE k.issuer = $1 AND k.key_type = 'env'
           AND ($2::text IS NULL OR (k.org, k.env) = ($2, $3))"
    )))
    .bind(issuer)
    .bind(org.map(OrgId::as_str))
    .bind(env.map(EnvName::as_str))
    .fetch_all(client)
    .await
    .map_err(database_error)?;
    Ok(rows
        .into_iter()
        .filter(|row| {
            let mut committed = row.claim_limits.0.committed;
            let members = nats_members.unwrap_or_else(|| {
                // Without cluster configuration, compare disk bytes per member.
                committed.disk_storage = row.reserved_disk_bytes;
                NonZeroU32::MIN
            });
            !row.published
                || row.needs_revocation
                || (row.active
                    && !env_limits(&row.desired, row.project_count, members)
                        .is_ok_and(|limits| committed == limits))
        })
        .map(|row| (row.org, row.env))
        .collect())
}

async fn read_env(
    client: &mut PgConnection,
    issuer: &str,
    org: &OrgId,
    env: &EnvName,
) -> Result<Option<StoredEnv>, Error> {
    sqlx::query_as(
        "SELECT private_key_envelope, public_key, issued_at, project_count, claim_limits,
                reserved_disk_bytes, published
         FROM identity.nats_key
         WHERE issuer = $1 AND key_type = 'env' AND org = $2 AND env = $3 FOR UPDATE",
    )
    .bind(issuer)
    .bind(org.as_str())
    .bind(env.as_str())
    .fetch_optional(client)
    .await
    .map_err(database_error)
}

pub(super) async fn ensure_env(
    client: &mut PgConnection,
    envelope: &Envelope,
    issuer: &str,
    (org, env): (&OrgId, &EnvName),
    project_count: Option<i32>,
    authority: &Authority,
    observe: impl AsyncFnOnce(&str, Limits, &ClaimLimits, bool)
        -> Result<(Limits, Option<AccountRevision>), Error>,
) -> Result<Option<(String, i64, Limits, i64, BTreeMap<String, i64>)>, Error> {
    let nats_members = authority.nats_members();
    let mut tx = client.begin().await.map_err(database_error)?;
    let existing = read_env(&mut tx, issuer, org, env).await?;
    let Some(count) = project_count.or_else(|| existing.as_ref().map(|key| key.project_count))
    else {
        tx.commit().await.map_err(database_error)?;
        return Ok(None);
    };
    if count == 0 && existing.is_none() {
        tx.commit().await.map_err(database_error)?;
        return Ok(None);
    }
    let refresh = project_count.is_none();
    let retry = refresh && existing.as_ref().is_some_and(|account| !account.published);
    let desired: Option<EnvLimits> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ENV_LIMITS} FROM registry.env e JOIN registry.org o ON o.id = e.org
         WHERE e.org = $1 AND e.env = $2 AND ((e.active AND o.active) OR $3)"
    )))
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(retry)
    .fetch_optional(&mut *tx)
    .await
    .map_err(database_error)?;
    let Some(limits) = limits_to_publish(
        desired.as_ref(),
        existing.as_ref(),
        refresh,
        count,
        nats_members,
    )?
    else {
        tx.commit().await.map_err(database_error)?;
        return Ok(None);
    };
    let revocations = revoked_users(&mut tx, issuer, org, env).await?;
    tx.commit().await.map_err(database_error)?;

    let revocations_pending = retry && !revocations.is_empty();
    let (prepared, mut limits) = if let Some(account) = existing {
        let (limits, resolver_revision) = observe(
            &account.key.public_key,
            limits,
            &account.claim_limits.0,
            revocations_pending,
        )
        .await?;
        (
            PreparedEnv::Existing {
                account,
                resolver_revision,
            },
            limits,
        )
    } else {
        let scope = Scope {
            org: Some(org.as_str()),
            env: Some(env.as_str()),
        };
        let context = nats_key_context(issuer, "env", scope);
        let pair = KeyPair::new_account();
        let packed = seal(envelope, &pair, &context).await?;
        (
            PreparedEnv::New {
                public_key: pair.public_key(),
                packed,
            },
            limits,
        )
    };

    let mut tx = client.begin().await.map_err(database_error)?;
    let (expected, observed) = match &prepared {
        PreparedEnv::Existing {
            account,
            resolver_revision,
        } => (Some(account), resolver_revision.as_ref()),
        PreparedEnv::New { .. } => (None, None),
    };
    if read_env(&mut tx, issuer, org, env).await?.as_ref() != expected {
        return Err(Error::new(
            "compare NATS environment account revision",
            std::io::Error::other("the stored account changed under its lock"),
        ));
    }
    let reserved = expected.map_or(0, |account| account.reserved_disk_bytes);
    let observed_disk = observed.map_or(0, |revision| revision.limits().disk_storage);
    // An unacknowledged decrease cannot free bytes for another environment.
    let mut disk_bytes = per_member_disk_bytes(limits.disk_storage, nats_members);
    let mut reservation = disk_bytes
        .max(per_member_disk_bytes(observed_disk, nats_members))
        .max(reserved);
    if reservation == reserved {
        bind_actor(&mut tx).await?;
    } else if let Err(error) =
        reserve_storage(&mut tx, reservation - reserved, authority.file_store_bytes()).await
    {
        let Some(account) = expected.filter(|_| revocations_pending && error.is_limit_refused())
        else {
            return Err(error);
        };
        // Publish the revocations. The next refresh tries the increase again.
        limits = account.claim_limits.0.current(observed);
        reservation = reserved;
        disk_bytes = reserved;
    }

    let (public_key, issued_at) = match prepared {
        PreparedEnv::Existing {
            account,
            resolver_revision,
        } if reservation == reserved
            && account.project_count == count
            && account.claim_limits.0.pending.unwrap_or(account.claim_limits.0.committed) == limits
            && resolver_revision.as_ref().is_none_or(|revision| {
                revision.iat < account.key.issued_at
                    || (revision.iat == account.key.issued_at
                        && revision.limits() == limits
                        && revision.revocations() == &revocations)
            }) =>
        {
            if account.published
                && resolver_revision
                    .as_ref()
                    .is_none_or(|revision| revision.iat < account.key.issued_at)
            {
                sqlx::query(
                    "UPDATE identity.nats_key SET published = false
                     WHERE issuer = $1 AND key_type = 'env' AND org = $2 AND env = $3",
                )
                .bind(issuer)
                .bind(org.as_str())
                .bind(env.as_str())
                .execute(&mut *tx)
                .await
                .map_err(database_error)?;
            }
            (account.key.public_key, account.key.issued_at)
        }
        PreparedEnv::Existing {
            account,
            resolver_revision,
        } => {
            let issued_at = sqlx::query_scalar(
                "UPDATE identity.nats_key
                 SET issued_at = GREATEST(issued_at + 1, $4::bigint + 1, floor(EXTRACT(EPOCH FROM clock_timestamp()))::bigint),
                     project_count = $5, claim_limits = $6, reserved_disk_bytes = $7, published = false
                 WHERE issuer = $1 AND key_type = 'env' AND org = $2 AND env = $3
                 RETURNING issued_at",
            )
            .bind(issuer)
            .bind(org.as_str())
            .bind(env.as_str())
            .bind(resolver_revision.map_or(account.key.issued_at, |revision| revision.iat))
            .bind(count)
            .bind(sqlx::types::Json(ClaimLimits {
                committed: account.claim_limits.0.committed,
                pending: Some(limits),
            }))
            .bind(reservation)
            .fetch_one(&mut *tx)
            .await
            .map_err(database_error)?;
            (account.key.public_key, issued_at)
        }
        PreparedEnv::New { public_key, packed } => {
            let issued_at = sqlx::query_scalar(
                "INSERT INTO identity.nats_key
                    (issuer, key_type, org, env, public_key, private_key_envelope, project_count,
                     claim_limits, reserved_disk_bytes, published)
                 VALUES ($1, 'env', $2, $3, $4, $5, $6, $7, $8, false) RETURNING issued_at",
            )
            .bind(issuer)
            .bind(org.as_str())
            .bind(env.as_str())
            .bind(&public_key)
            .bind(packed)
            .bind(count)
            .bind(sqlx::types::Json(ClaimLimits {
                committed: Limits::default(),
                pending: Some(limits),
            }))
            .bind(reservation)
            .fetch_one(&mut *tx)
            .await
            .map_err(database_error)?;
            (public_key, issued_at)
        }
    };
    tx.commit().await.map_err(database_error)?;
    Ok(Some((
        public_key,
        issued_at,
        limits,
        disk_bytes,
        revocations,
    )))
}

fn limits_to_publish(
    desired: Option<&EnvLimits>,
    existing: Option<&StoredEnv>,
    refresh: bool,
    count: i32,
    nats_members: NonZeroU32,
) -> Result<Option<Limits>, Error> {
    let limits = match desired {
        Some(desired) => env_limits(desired, count, nats_members)?,
        None if refresh => return Ok(None),
        None => return Err(Error::scope_refused()),
    };
    let unchanged = refresh
        && existing
            .is_some_and(|account| account.published && account.claim_limits.0.committed == limits);
    Ok((!unchanged).then_some(limits))
}

async fn reserve_storage(
    tx: &mut Transaction<'_, Postgres>,
    increase: i64,
    file_store_bytes: i64,
) -> Result<(), Error> {
    // All environments share the file store. This lock covers only SQL writes.
    lock(tx, "wamn NATS file store").await?;
    let available: bool = sqlx::query_scalar(
        "SELECT COALESCE(sum(reserved_disk_bytes), 0) + $1::bigint <= $2::bigint
         FROM identity.nats_key WHERE key_type = 'env'",
    )
    .bind(increase)
    .bind(file_store_bytes)
    .fetch_one(&mut **tx)
    .await
    .map_err(database_error)?;
    if !available {
        return Err(Error::limit_refused("NATS file store capacity exceeded"));
    }
    Ok(())
}

pub(super) async fn acknowledge(
    client: &mut PgConnection,
    issuer: &str,
    (org, env): (&OrgId, &EnvName),
    issued_at: i64,
    limits: Limits,
    disk_bytes: i64,
) -> Result<(), Error> {
    let mut tx = client.begin().await.map_err(database_error)?;
    bind_actor(&mut tx).await?;
    // A status change can stage a newer revision while the resolver publishes this one.
    sqlx::query(
        "UPDATE identity.nats_key SET published = true, claim_limits = $4, reserved_disk_bytes = $5
         WHERE issuer = $1 AND key_type = 'env' AND org = $2 AND env = $3
           AND issued_at = $6 AND (NOT published OR claim_limits <> $4 OR reserved_disk_bytes <> $5)",
    )
    .bind(issuer)
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(sqlx::types::Json(ClaimLimits {
        committed: limits,
        pending: None,
    }))
    .bind(disk_bytes)
    .bind(issued_at)
    .execute(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)
}

/// Stage revocations and mark the corresponding account revision for publication.
pub(super) async fn stage_revocations(
    client: &mut PgConnection,
    issuer: &str,
    org: &OrgId,
    env: &EnvName,
) -> Result<(), Error> {
    let mut tx = client.begin().await.map_err(database_error)?;
    let updated = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE identity.nats_user u SET revoked_at = u.issued_at
         FROM registry.env e
         WHERE (u.org, u.env) = (e.org, e.env)
           AND u.issuer = $1 AND u.org = $2 AND u.env = $3
           AND {USER_NEEDS_REVOCATION}"
    )))
    .bind(issuer)
    .bind(org.as_str())
    .bind(env.as_str())
    .execute(&mut *tx)
    .await
    .map_err(database_error)?;
    if updated.rows_affected() > 0 {
        mark_unpublished(&mut tx, issuer, org, env).await?;
    }
    tx.commit().await.map_err(database_error)
}

async fn mark_unpublished(
    tx: &mut Transaction<'_, Postgres>,
    issuer: &str,
    org: &OrgId,
    env: &EnvName,
) -> Result<(), Error> {
    bind_actor(tx).await?;
    sqlx::query(
        "UPDATE identity.nats_key SET published = false,
         issued_at = GREATEST(issued_at + 1, floor(EXTRACT(EPOCH FROM clock_timestamp()))::bigint)
         WHERE issuer = $1 AND org = $2 AND env = $3 AND key_type = 'env'",
    )
    .bind(issuer)
    .bind(org.as_str())
    .bind(env.as_str())
    .execute(&mut **tx)
    .await
    .map_err(database_error)?;
    Ok(())
}

/// Replace the live device key or revoke it without a replacement.
pub(super) async fn stage_device(
    client: &mut PgConnection,
    issuer: &str,
    (org, env, project): (&OrgId, &EnvName, &ProjectId),
    device: &str,
    replacement: Option<(&str, i64)>,
) -> Result<(), Error> {
    let mut tx = client.begin().await.map_err(database_error)?;
    let revoked = sqlx::query(
        "UPDATE identity.nats_user SET revoked_at = issued_at
         WHERE issuer = $1 AND org = $2 AND env = $3 AND project = $4 AND device = $5
           AND revoked_at IS NULL AND public_key IS DISTINCT FROM $6",
    )
    .bind(issuer)
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(project.as_str())
    .bind(device)
    .bind(replacement.map(|(key, _)| key))
    .execute(&mut *tx)
    .await
    .map_err(database_error)?;
    if let Some((key, issued_at)) = replacement
        && !record_user(
            &mut tx,
            issuer,
            (org, env, Some(project)),
            Some(device),
            key,
            issued_at,
        )
        .await?
    {
        return Err(Error::scope_refused());
    }
    if replacement.is_some() || revoked.rows_affected() > 0 {
        mark_unpublished(&mut tx, issuer, org, env).await?;
    }
    tx.commit().await.map_err(database_error)
}

async fn revoked_users(
    client: &mut PgConnection,
    issuer: &str,
    org: &OrgId,
    env: &EnvName,
) -> Result<BTreeMap<String, i64>, Error> {
    let rows = sqlx::query_as::<_, (String, i64)>(
        "SELECT public_key, revoked_at FROM identity.nats_user
         WHERE issuer = $1 AND org = $2 AND env = $3 AND revoked_at IS NOT NULL",
    )
    .bind(issuer)
    .bind(org.as_str())
    .bind(env.as_str())
    .fetch_all(client)
    .await
    .map_err(database_error)?;
    Ok(rows.into_iter().collect())
}

// The insert trigger locks and checks the environment and project flags.
pub(super) async fn record_user(
    client: &mut PgConnection,
    issuer: &str,
    (org, env, project): (&OrgId, &EnvName, Option<&ProjectId>),
    device: Option<&str>,
    public_key: &str,
    issued_at: i64,
) -> Result<bool, Error> {
    let updated = sqlx::query(
        "INSERT INTO identity.nats_user (issuer, org, env, project, public_key, instance_suffix, issued_at, device)
         SELECT $1, $2, $3, $4, $5, d.instance_suffix, $6, $7
         FROM registry.env e JOIN registry.org o ON o.id = e.org
         LEFT JOIN registry.project_env d ON (d.org, d.env, d.project) = (e.org, e.env, $4)
         WHERE (e.org, e.env) = ($2, $3) AND o.active
           AND ($4 IS NULL OR d.active)
         ON CONFLICT (issuer, org, env, public_key) DO UPDATE
           SET issued_at = GREATEST(identity.nats_user.issued_at, EXCLUDED.issued_at)
           WHERE identity.nats_user.project IS NOT DISTINCT FROM EXCLUDED.project
             AND identity.nats_user.instance_suffix IS NOT DISTINCT FROM EXCLUDED.instance_suffix
             AND identity.nats_user.device IS NOT DISTINCT FROM EXCLUDED.device
             AND identity.nats_user.revoked_at IS NULL",
    )
    .bind(issuer)
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(project.map(ProjectId::as_str))
    .bind(public_key)
    .bind(issued_at)
    .bind(device)
    .execute(client)
    .await
    .map_err(database_error)?;
    Ok(updated.rows_affected() != 0)
}

pub(super) async fn env_key(
    client: &mut PgConnection,
    envelope: &Envelope,
    issuer: &str,
    org: &OrgId,
    env: &EnvName,
) -> Result<Option<KeyPair>, Error> {
    let row: Option<StoredKey> = sqlx::query_as(
        "SELECT private_key_envelope, public_key, issued_at
         FROM identity.nats_key
         WHERE issuer = $1 AND key_type = 'env' AND org = $2 AND env = $3 AND project_count > 0",
    )
    .bind(issuer)
    .bind(org.as_str())
    .bind(env.as_str())
    .fetch_optional(client)
    .await
    .map_err(database_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let scope = Scope {
        org: Some(org.as_str()),
        env: Some(env.as_str()),
    };
    let key = open(envelope, &row, &nats_key_context(issuer, "env", scope)).await?;
    Ok(Some(key.pair))
}

async fn read(
    client: &mut PgConnection,
    issuer: &str,
    key_name: &str,
    scope: Scope<'_>,
) -> Result<Option<StoredKey>, Error> {
    sqlx::query_as(
        "SELECT private_key_envelope, public_key, issued_at FROM identity.nats_key
         WHERE issuer = $1 AND key_type = $2
               AND org IS NOT DISTINCT FROM $3 AND env IS NOT DISTINCT FROM $4",
    )
    .bind(issuer)
    .bind(key_name)
    .bind(scope.org)
    .bind(scope.env)
    .fetch_optional(client)
    .await
    .map_err(database_error)
}

fn nats_key_context(issuer: &str, key_type: &str, scope: Scope<'_>) -> Vec<u8> {
    serde_json::to_vec(&("nats-key", issuer, key_type, scope.org, scope.env))
        .expect("serialize NATS key context")
}

async fn seal(envelope: &Envelope, pair: &KeyPair, context: &[u8]) -> Result<Vec<u8>, Error> {
    let seed = Zeroizing::new(
        pair.seed()
            .map_err(|source| Error::new("encode NATS seed", source))?,
    );
    let encrypted = envelope
        .encrypt(seed.as_bytes(), context)
        .await
        .map_err(|source| Error::new("encrypt NATS seed", source))?;
    serde_json::to_vec(&encrypted).map_err(|source| Error::new("encode NATS seed envelope", source))
}

async fn open(envelope: &Envelope, row: &StoredKey, context: &[u8]) -> Result<Key, Error> {
    let encrypted: Encrypted = serde_json::from_slice(&row.private_key_envelope)
        .map_err(|source| Error::new("decode NATS seed envelope", source))?;
    let plaintext = envelope
        .decrypt(&encrypted, context)
        .await
        .map_err(|source| Error::new("decrypt NATS seed", source))?;
    let seed = std::str::from_utf8(plaintext.expose())
        .map_err(|source| Error::new("decode NATS seed", source))?;
    let pair = KeyPair::from_seed(seed).map_err(|source| Error::new("decode NATS seed", source))?;
    if pair.public_key() != row.public_key {
        return Err(Error::new(
            "verify stored NATS key",
            std::io::Error::other("NKey differs from stored public key"),
        ));
    }
    Ok(Key {
        pair,
        issued_at: row.issued_at,
    })
}

#[cfg(test)]
mod tests {
    use super::{ClaimLimits, EnvLimits, Limits, NonZeroU32, StoredEnv, StoredKey, limits_to_publish};

    #[test]
    fn refresh_publishes_a_registry_raise_after_a_pending_decrease() {
        let account = StoredEnv {
            key: StoredKey {
                private_key_envelope: Vec::new(),
                public_key: String::new(),
                issued_at: 1,
            },
            project_count: 1,
            claim_limits: sqlx::types::Json(ClaimLimits {
                committed: Limits {
                    conn: 96,
                    ..Limits::default()
                },
                pending: Some(Limits {
                    conn: 64,
                    ..Limits::default()
                }),
            }),
            reserved_disk_bytes: 0,
            published: false,
        };
        let registry = EnvLimits {
            connections: 112,
            consumers: 0,
            subscriptions: 0,
            payload_bytes: 0,
            streams_per_project: 0,
            disk_bytes_per_project: 0,
        };
        let limits = limits_to_publish(
            Some(&registry),
            Some(&account),
            true,
            account.project_count,
            NonZeroU32::MIN,
        )
        .unwrap()
        .expect("the raised limit needs publication");
        assert_eq!(limits.conn, 112);
    }
}
