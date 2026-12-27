//! Store NATS keys and publish environment account revisions.

use std::{error, num::NonZeroU32};

use crate::nats::{
    self, AccountRevision, Authority, Bootstrap, BootstrapKeys, Error, Limits, User,
    per_member_disk_bytes,
};
use nkeys::KeyPairType;
use sqlx::PgConnection;
use wamn_envelope::encryption::Envelope;
use wamn_identity_protocol::nats::{RevokeDevice, SignDevice, SignUser, UserPurpose};
use wamn_registry::{DeviceName, EnvName, OrgId, name};

use crate::{session_token, workload_identity};

use super::nats_store::{self, ClaimLimits};

/// Create or load the platform's immutable keys before signing its credentials.
pub async fn bootstrap(
    client: &mut PgConnection,
    issuer: &str,
    envelope: &Envelope,
    file_store_bytes: i64,
    nats_members: NonZeroU32,
) -> Result<Bootstrap, Error> {
    let root = nats_store::platform_key(
        client,
        envelope,
        issuer,
        "operator-root",
        KeyPairType::Operator,
    )
    .await?;
    let system = nats_store::platform_key(
        client,
        envelope,
        issuer,
        "system-account",
        KeyPairType::Account,
    )
    .await?;
    let platform = nats_store::platform_key(
        client,
        envelope,
        issuer,
        "platform-account",
        KeyPairType::Account,
    )
    .await?;
    let runtime_operator = nats_store::platform_key(
        client,
        envelope,
        issuer,
        "runtime-operator",
        KeyPairType::User,
    )
    .await?;
    nats::bootstrap(
        BootstrapKeys {
            root,
            system,
            platform,
            runtime_operator,
        },
        file_store_bytes,
        nats_members,
    )
}

/// NATS allocates streams for retained projects too. Only active projects need a host.
pub async fn project_count(
    client: &mut PgConnection,
    org: &OrgId,
    env: &EnvName,
    include_retained: bool,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM registry.project_env WHERE org=$1 AND env=$2 AND (active OR ($3 AND applied IS NOT NULL))",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(include_retained)
    .fetch_one(client)
    .await
}

/// List registered accounts with an unpublished revision or changed limits.
pub async fn accounts_to_refresh(
    client: &mut PgConnection,
    issuer: &str,
    authority: &Authority,
) -> Result<Vec<(String, String)>, Error> {
    nats_store::accounts_to_refresh(client, issuer, None, Some(authority.nats_members())).await
}

/// Check whether the stored account needs a resolver update under its environment lock.
pub async fn account_needs_refresh(
    client: PgConnection,
    issuer: &str,
    org: &OrgId,
    env: &EnvName,
) -> Result<bool, Error> {
    nats_store::with_env_lock(client, issuer, (org, env), async |client| {
        nats_store::accounts_to_refresh(client, issuer, Some((org, env)), None)
            .await
            .map(|accounts| !accounts.is_empty())
    })
    .await
}

/// Persist and publish the environment account under its session lock.
///
/// A project count from the apply or teardown request sets stream allocations.
/// With no count, refresh the stored allocation if the account is still in use.
/// The dedicated database connection is consumed. The system-account request
/// returns NATS resolver and monitoring payloads.
///
/// # Errors
///
/// Returns an error on key, SQL or NATS failure, or if the limits conflict with
/// current use or the installation's file store capacity.
pub async fn ensure_env<B, E, F>(
    authority: &Authority,
    client: PgConnection,
    envelope: &Envelope,
    (issuer, org, env): (&str, &OrgId, &EnvName),
    project_count: Option<i32>,
    request: impl Fn(String, &'static [u8], nats::Replies) -> F + Sync,
    publish: impl AsyncFnOnce(&str, i64, String) -> Result<(), E>,
) -> Result<Option<String>, Error>
where
    B: AsRef<[u8]>,
    F: Future<Output = Result<Vec<B>, E>> + Send,
    E: error::Error + Send + Sync + 'static,
{
    nats_store::with_env_lock(client, issuer, (org, env), async |client| {
        publish_locked(
            authority,
            client,
            envelope,
            (issuer, org, env),
            project_count,
            request,
            publish,
        )
        .await
    })
    .await
}

async fn publish_locked<B, E, F>(
    authority: &Authority,
    client: &mut PgConnection,
    envelope: &Envelope,
    (issuer, org, env): (&str, &OrgId, &EnvName),
    project_count: Option<i32>,
    request: impl Fn(String, &'static [u8], nats::Replies) -> F + Sync,
    publish: impl AsyncFnOnce(&str, i64, String) -> Result<(), E>,
) -> Result<Option<String>, Error>
where
    B: AsRef<[u8]>,
    F: Future<Output = Result<Vec<B>, E>> + Send,
    E: error::Error + Send + Sync + 'static,
{
    nats_store::stage_revocations(client, issuer, org, env).await?;
    // Keep the resolver lookup and usage checks off the request future's stack.
    let Some((public_key, issued_at, limits, revocations)) = Box::pin(nats_store::ensure_env(
        client,
        envelope,
        issuer,
        (org, env),
        project_count,
        authority,
        async |subject, desired, stored, revocations_pending| {
            observe_account(subject, desired, stored, revocations_pending, &request).await
        },
    ))
    .await?
    else {
        return Ok(None);
    };
    let jwt = authority.env_account(org, env, &public_key, issued_at, limits, &revocations)?;
    publish(&public_key, issued_at, jwt)
        .await
        .map_err(|source| Error::new("publish NATS environment account", source))?;
    let disk_bytes = per_member_disk_bytes(limits.disk_storage, authority.nats_members());
    nats_store::acknowledge(client, issuer, (org, env), issued_at, limits, disk_bytes).await?;
    Ok(Some(public_key))
}

/// A control request within the authenticated org.
#[derive(Debug)]
pub enum DeviceChange {
    Sign(SignDevice),
    Revoke(RevokeDevice),
}

/// Commit the device change and publish pending revocations under one account lock.
/// Signing returns no JWT if the environment account is absent.
pub async fn change_device<B, E, F>(
    authority: &Authority,
    client: PgConnection,
    envelope: &Envelope,
    (issuer, org): (&str, &OrgId),
    change: DeviceChange,
    request: impl Fn(String, &'static [u8], nats::Replies) -> F + Sync,
    publish: impl AsyncFnOnce(&str, i64, String) -> Result<(), E>,
) -> Result<Option<String>, Error>
where
    B: AsRef<[u8]>,
    F: Future<Output = Result<Vec<B>, E>> + Send,
    E: error::Error + Send + Sync + 'static,
{
    let (env, project, device, login) = match change {
        DeviceChange::Sign(request) => (
            request.env,
            request.project,
            request.device,
            Some((request.public_key, request.expires_at)),
        ),
        DeviceChange::Revoke(request) => (request.env, request.project, request.device, None),
    };
    let device: DeviceName = device.try_into().map_err(|_| Error::scope_refused())?;
    nats_store::with_env_lock(client, issuer, (org, &env), async |client| {
        let (jwt, replacement) = if let Some((public_key, expires_at)) = &login {
            let Some(key) = nats_store::env_key(client, envelope, issuer, org, &env).await? else {
                return Ok(None);
            };
            let issued_at = session_token::unix_seconds()
                .map_err(|source| Error::new("read NATS signing time", source))?;
            if *expires_at <= issued_at {
                return Err(Error::scope_refused());
            }
            let permissions = nats::Permissions {
                pub_: nats::SubjectPermission {
                    allow: vec![wamn_event::device_topic_filter(
                        org, &project, &env, &device,
                    )],
                    deny: vec![],
                },
                sub: nats::SubjectPermission {
                    allow: vec![
                        name::edge_device_subject(org, &project, &env, device.as_str()),
                        format!("{}.>", name::nats_user_inbox(public_key)),
                    ],
                    deny: vec![],
                },
                resp: Some(nats::ResponsePermission {
                    max: 1,
                    ttl: 60_000_000_000,
                }),
            };
            let user = User {
                public_key,
                name: device.as_str(),
                permissions: &permissions,
                expires_at: Some(*expires_at),
            };
            let jwt = nats::sign_user(nats::ConnectionType::WebSocket, &key, &user, issued_at)?;
            (Some(jwt), Some((public_key.as_str(), issued_at)))
        } else {
            (None, None)
        };
        nats_store::stage_device(
            client,
            issuer,
            (org, &env, &project),
            device.as_str(),
            replacement,
        )
        .await?;
        publish_locked(
            authority,
            client,
            envelope,
            (issuer, org, &env),
            None,
            request,
            publish,
        )
        .await?;
        Ok(jwt)
    })
    .await
}

async fn observe_account<B, E, F>(
    subject: &str,
    desired: Limits,
    stored: &ClaimLimits,
    revocations_pending: bool,
    request: &(impl Fn(String, &'static [u8], nats::Replies) -> F + Sync),
) -> Result<(Limits, Option<AccountRevision>), Error>
where
    B: AsRef<[u8]>,
    F: Future<Output = Result<Vec<B>, E>> + Send,
    E: error::Error + Send + Sync + 'static,
{
    let lookup = nats::LOOKUP_SUBJECT.replacen('*', subject, 1);
    let jwt = request(lookup, b"", nats::Replies::One)
        .await
        .map_err(|source| Error::new("look up NATS environment account claim", source))?
        .pop()
        .ok_or_else(|| {
            Error::new(
                "look up NATS environment account claim",
                std::io::Error::other("the NATS resolver sent no reply"),
            )
        })?;
    let observed = nats::account_revision(jwt.as_ref())?;
    let baseline = stored
        .committed
        .max(stored.pending.unwrap_or(stored.committed));
    let current = observed
        .as_ref()
        .map_or(baseline, |revision| baseline.max(revision.limits()));
    if current.exceeds(desired)
        && let Err(error) = nats::check_shrink(subject, current, desired, request).await
    {
        if revocations_pending && error.is_limit_refused() {
            // Publish the revocations without reducing any member's limits.
            return Ok((current, observed));
        }
        return Err(error);
    }
    Ok((desired, observed))
}

/// Authorize the workload against its current mapping and sign under the account lock.
/// Record revocable user keys before returning their JWTs.
pub async fn env_user(
    client: PgConnection,
    envelope: &Envelope,
    issuer: &str,
    (namespace, account): (&str, &str),
    request: &SignUser,
    user: &User<'_>,
) -> Result<Option<String>, Error> {
    let (org, env) = (&request.org, &request.env);
    nats_store::with_env_lock(client, issuer, (org, env), async |client| {
        let Some(key) = nats_store::env_key(client, envelope, issuer, org, env).await? else {
            return Ok(None);
        };
        let Some(mapping) = workload_identity::mapped_env(client, namespace)
            .await
            .map_err(nats_store::database_error)?
        else {
            return Err(Error::scope_refused());
        };
        let project = workload_identity::project(&request.purpose);
        let project_active = if let Some(project) = project {
            workload_identity::project_active(client, &mapping, project)
                .await
                .map_err(nats_store::database_error)?
        } else {
            false
        };
        if !workload_identity::user_allowed(&mapping, account, request, project_active) {
            return Err(Error::scope_refused());
        }
        let issued_at = session_token::unix_seconds()
            .map_err(|source| Error::new("read NATS signing time", source))?;
        let job_user = matches!(
            request.purpose,
            UserPurpose::StreamAdmin | UserPurpose::Recovery { .. }
        );
        if job_user != user.expires_at.is_some()
            || user.expires_at.is_some_and(|expiry| expiry <= issued_at)
        {
            return Err(Error::scope_refused());
        }
        let jwt = nats::sign_user(nats::ConnectionType::Standard, &key, user, issued_at)?;
        if (!job_user || project.is_some())
            && !nats_store::record_user(
                client,
                issuer,
                (org, env, project),
                None,
                user.public_key,
                issued_at,
            )
            .await?
        {
            return Err(Error::scope_refused());
        }
        Ok(Some(jwt))
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::{
        convert::Infallible,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use tokio::time::{Instant, sleep};

    use super::{ClaimLimits, Error, Limits, nats, observe_account};

    #[tokio::test(start_paused = true)]
    async fn stale_observed_claim_does_not_skip_the_usage_check() {
        let desired = Limits {
            conn: 80,
            ..Limits::default()
        };
        let stale = Limits { conn: 64, ..desired };
        let payload = serde_json::to_vec(&serde_json::json!({
            "iat": 1,
            "nats": { "limits": stale }
        }))
        .unwrap();
        let jwt = format!("header.{}.signature", URL_SAFE_NO_PAD.encode(payload));
        let request = |subject, _, replies| {
            let jwt = &jwt;
            async move {
                let body = match replies {
                    nats::Replies::One => {
                        assert_eq!(subject, "$SYS.REQ.ACCOUNT.account.CLAIMS.LOOKUP");
                        jwt.as_bytes()
                    }
                    nats::Replies::All => {
                        assert_eq!(subject, "$SYS.REQ.ACCOUNT.account.STATZ");
                        br#"{"data":{"account_statz":[{"acc":"account","total_conns":81,"num_subscriptions":0}]}}"#
                    }
                };
                Ok::<_, Infallible>(vec![body])
            }
        };
        for (committed, pending) in [(96, None), (64, Some(96))] {
            let stored = ClaimLimits {
                committed: Limits {
                    conn: committed,
                    ..desired
                },
                pending: pending.map(|conn| Limits { conn, ..desired }),
            };
            let result = observe_account("account", desired, &stored, false, &request).await;
            assert!(
                result.is_err_and(|error| error.is_limit_refused()),
                "expected a usage refusal with committed {committed} and pending {pending:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn refused_storage_decrease_allows_pending_revocations() {
        let committed = Limits {
            disk_storage: 512,
            streams: 1,
            ..Limits::default()
        };
        let stored = ClaimLimits {
            committed,
            pending: None,
        };
        let desired = Limits {
            disk_storage: 128,
            ..committed
        };
        let payload = serde_json::to_vec(&serde_json::json!({
            "iat": 1,
            "nats": { "limits": committed }
        }))
        .unwrap();
        let jwt = format!("header.{}.signature", URL_SAFE_NO_PAD.encode(payload));
        let request = |subject, _, replies| {
            let jwt = &jwt;
            async move {
                let body = match replies {
                    nats::Replies::One => jwt.as_bytes(),
                    nats::Replies::All => {
                        assert_eq!(subject, "$SYS.REQ.ACCOUNT.account.JSZ");
                        br#"{"data":{"id":"account","storage":1,"stream_detail":[{"name":"events","config":{"max_bytes":256,"num_replicas":1},"state":{"consumer_count":0}}]}}"#
                    }
                };
                Ok::<_, Infallible>(vec![body])
            }
        };
        let result = observe_account("account", desired, &stored, false, &request).await;
        assert!(result.is_err_and(|error| error.is_limit_refused()));

        let (limits, _) = observe_account("account", desired, &stored, true, &request)
            .await
            .expect("the existing stream must not block revocation publication");
        assert_eq!(limits, committed);
    }

    const STALE_USAGE: &[u8] = br#"{"data":{"id":"account","storage":256}}"#;
    const CLEARED_USAGE: &[u8] = br#"{"data":{"id":"account","storage":0}}"#;
    const DECREASED_STORAGE: i64 = 128;

    #[tokio::test(start_paused = true)]
    async fn storage_decrease_accepts_usage_that_clears() {
        let reads = AtomicUsize::new(0);
        let start = Instant::now();
        let limits = observe_storage_decrease(|| async {
            if reads.fetch_add(1, Ordering::Relaxed) == 0 {
                STALE_USAGE
            } else {
                CLEARED_USAGE
            }
        })
        .await
        .expect("cleared usage permits the decrease");
        assert_eq!(limits.disk_storage, DECREASED_STORAGE);
        assert!(start.elapsed() > Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn storage_decrease_refuses_persistent_conflict_after_three_seconds() {
        let start = Instant::now();
        let error = observe_storage_decrease(|| async {
            sleep(Duration::from_millis(400)).await;
            STALE_USAGE
        })
        .await
        .expect_err("usage still exceeds the requested limit");
        assert_eq!(start.elapsed(), Duration::from_secs(3));
        assert!(error.is_limit_refused());
    }

    #[tokio::test(start_paused = true)]
    async fn storage_decrease_without_conflict_reads_once_and_returns_immediately() {
        let reads = AtomicUsize::new(0);
        let start = Instant::now();
        let limits = observe_storage_decrease(|| async {
            reads.fetch_add(1, Ordering::Relaxed);
            CLEARED_USAGE
        })
        .await
        .expect("usage already fits the lower limit");
        assert_eq!(limits.disk_storage, DECREASED_STORAGE);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    async fn observe_storage_decrease<F>(usage: impl Fn() -> F + Sync) -> Result<Limits, Error>
    where
        F: Future<Output = &'static [u8]> + Send,
    {
        let committed = Limits {
            disk_storage: 512,
            ..Limits::default()
        };
        let stored = ClaimLimits {
            committed,
            pending: None,
        };
        let desired = Limits {
            disk_storage: DECREASED_STORAGE,
            ..committed
        };
        let payload = serde_json::to_vec(&serde_json::json!({
            "iat": 1,
            "nats": { "limits": committed }
        }))
        .unwrap();
        let jwt = format!("header.{}.signature", URL_SAFE_NO_PAD.encode(payload));
        let request = |_, _, replies| {
            let jwt = &jwt;
            let usage = &usage;
            async move {
                let body = match replies {
                    nats::Replies::One => jwt.as_bytes(),
                    nats::Replies::All => usage().await,
                };
                Ok::<_, Infallible>(vec![body])
            }
        };
        observe_account("account", desired, &stored, false, &request)
            .await
            .map(|(limits, _)| limits)
    }
}
