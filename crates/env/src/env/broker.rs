//! Environment-owned NATS credentials and the environment's resolver account.

use std::path::Path;

use anyhow::Context as _;
use wamn_broker::nats::{CREDENTIALS_KEY, credentials_inbox};
use wamn_identity_client::{IDENTITY_CA, nats::NatsClient};
use wamn_identity_protocol::nats::{ENV_USERS, EnsureAccount, SignUser, UserPurpose, UserRefusal};
use wamn_registry::{EnvName, OrgId, Triple, name};
use zeroize::Zeroizing;

use super::Platform;

fn identity_client(issuer: &str) -> anyhow::Result<NatsClient> {
    NatsClient::new(issuer, Path::new(IDENTITY_CA))
}

pub(super) async fn configure(
    platform: &Platform,
    org: &OrgId,
    env: &EnvName,
    count: u32,
) -> anyhow::Result<()> {
    let identity = identity_client(&platform.identity_issuer)?;
    set_limit(&identity, org, env, count).await?;
    // An empty account accepts limit updates but cannot issue users.
    if count == 0 {
        return Ok(());
    }
    for (purpose_name, user) in ENV_USERS {
        ensure_user(
            platform,
            &identity,
            (org, env),
            (
                &name::env_nats_secret(org, env, purpose_name),
                CREDENTIALS_KEY,
            ),
            user,
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn configure_project(
    platform: &Platform,
    triple: &Triple,
) -> anyhow::Result<String> {
    let identity = identity_client(&platform.identity_issuer)?;
    let (secret, entry) = cdc_secret_entry(triple);
    ensure_user(
        platform,
        &identity,
        (&triple.org, &triple.env),
        (&secret, &entry),
        UserPurpose::Cdc {
            project: triple.project.clone(),
        },
    )
    .await
}

pub(super) fn cdc_secret_entry(triple: &Triple) -> (String, String) {
    (
        name::env_nats_secret(&triple.org, &triple.env, "cdc"),
        format!("{}.creds", triple.project),
    )
}

pub(super) async fn after_delete(
    platform: &Platform,
    org: &OrgId,
    env: &EnvName,
    system: &crate::registry::lifecycle_lock::LifecycleLock,
) -> anyhow::Result<()> {
    if !crate::env_sql_effects::env_active(system, org, env).await? {
        return Ok(());
    }
    let remaining = crate::env_sql_effects::project_count(system, org, env, true).await?;
    let identity = identity_client(&platform.identity_issuer)?;
    set_limit(&identity, org, env, remaining).await
}

async fn set_limit(
    identity: &NatsClient,
    org: &OrgId,
    env: &EnvName,
    count: u32,
) -> anyhow::Result<()> {
    identity
        .ensure_account(&EnsureAccount {
            org: org.clone(),
            env: env.clone(),
            project_count: count,
        })
        .await?;
    Ok(())
}

async fn ensure_user(
    platform: &Platform,
    identity: &NatsClient,
    (org, env): (&OrgId, &EnvName),
    (secret, entry): (&str, &str),
    purpose: UserPurpose,
) -> anyhow::Result<String> {
    let stored = read_user(platform, secret, entry).await?;
    let request = SignUser {
        org: org.clone(),
        env: env.clone(),
        purpose,
        public_key: String::new(),
    };
    let (public_key, replacement) = issue_user(
        request,
        stored.as_deref().map(String::as_str),
        async |request| identity.sign_user(request).await,
    )
    .await?;
    if let Some(creds) = replacement {
        platform
            .cluster
            .client
            .patch_namespaced_secret_data(
                &platform.cluster.namespace,
                secret,
                entry,
                creds.as_bytes(),
            )
            .await?;
    }
    Ok(public_key)
}

async fn issue_user(
    mut request: SignUser,
    stored: Option<&str>,
    sign: impl AsyncFn(&SignUser) -> anyhow::Result<wamn_identity_protocol::nats::SignedUser>,
) -> anyhow::Result<(String, Option<Zeroizing<String>>)> {
    if let Some(creds) = stored {
        let inbox = credentials_inbox(creds)?;
        let (_, public_key) = inbox
            .rsplit_once('.')
            .context("credentials have no NATS user key")?;
        request.public_key.push_str(public_key);
        match sign(&request).await {
            Ok(signed) => {
                let replacement = if matches!(request.purpose, UserPurpose::Cdc { .. }) {
                    let key = credential_key(creds)?;
                    anyhow::ensure!(
                        key.public_key() == request.public_key,
                        "NATS user key does not match its JWT"
                    );
                    Some(credentials(&key, &signed)?)
                } else {
                    None
                };
                return Ok((request.public_key, replacement));
            }
            Err(error) if error.downcast_ref::<UserRefusal>() == Some(&UserRefusal::Scope) => {
                // The previous key stays revoked after reactivation.
            }
            Err(error) => return Err(error),
        }
    }
    let key = nkeys::KeyPair::new_user();
    request.public_key = key.public_key();
    let signed = sign(&request).await?;
    Ok((request.public_key, Some(credentials(&key, &signed)?)))
}

fn credential_key(creds: &str) -> anyhow::Result<nkeys::KeyPair> {
    let seed = creds
        .lines()
        .skip_while(|line| line.trim() != "-----BEGIN USER NKEY SEED-----")
        .nth(1)
        .context("NATS credentials have no user seed")?;
    nkeys::KeyPair::from_seed(seed.trim()).context("decode NATS user key")
}

fn credentials(
    key: &nkeys::KeyPair,
    signed: &wamn_identity_protocol::nats::SignedUser,
) -> anyhow::Result<Zeroizing<String>> {
    let creds = wamn_identity::nats::credentials(&signed.jwt, key)?;
    anyhow::ensure!(
        credentials_inbox(&creds)? == signed.inbox_prefix,
        "identity returned an unexpected NATS inbox"
    );
    Ok(creds)
}

async fn read_user(
    platform: &Platform,
    name: &str,
    entry: &str,
) -> anyhow::Result<Option<Zeroizing<String>>> {
    let Some(bytes) = platform.cluster.read_credentials(name, entry).await? else {
        return Ok(None);
    };
    let bytes = Zeroizing::new(bytes);
    let credentials = std::str::from_utf8(&bytes).context("broker credentials are invalid")?;
    Ok(Some(Zeroizing::new(credentials.to_owned())))
}

pub(super) async fn workflow_inbox(
    platform: &Platform,
    org: &OrgId,
    env: &EnvName,
) -> anyhow::Result<String> {
    let name = name::env_nats_secret(org, env, "workflow");
    let creds = read_user(platform, &name, CREDENTIALS_KEY)
        .await?
        .context("workflow NATS credential is absent")?;
    credentials_inbox(&creds)
}

/// Obtain short-lived credentials bound to this Job's key and projected pod token.
pub(super) async fn job_user(
    platform: &Platform,
    org: &OrgId,
    env: &EnvName,
    purpose: UserPurpose,
) -> anyhow::Result<Zeroizing<String>> {
    let identity = identity_client(&platform.identity_issuer)?;
    let key = nkeys::KeyPair::new_user();
    let signed = identity
        .sign_user(&SignUser {
            org: org.clone(),
            env: env.clone(),
            purpose,
            public_key: key.public_key(),
        })
        .await?;
    credentials(&key, &signed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wamn_identity_protocol::nats::SignedUser;

    #[tokio::test]
    async fn renewing_cdc_credentials_replaces_the_signed_claim_and_keeps_the_key()
    -> anyhow::Result<()> {
        use nkeys::KeyPair;
        use std::num::NonZeroU32;
        use wamn_identity::nats::{self, BootstrapKeys, Key, Permissions, SubjectPermission, User};

        let at = |pair| Key { pair, issued_at: 1 };
        let bootstrap = nats::bootstrap(
            BootstrapKeys {
                root: at(KeyPair::new_operator()),
                system: at(KeyPair::new_account()),
                platform: at(KeyPair::new_account()),
                runtime_operator: at(KeyPair::new_user()),
            },
            1 << 20,
            NonZeroU32::MIN,
        )?;
        let key = KeyPair::new_user();
        let public_key = key.public_key();
        let inbox_prefix = name::nats_user_inbox(&public_key);
        let sign = |publish| {
            bootstrap.authority.platform_user(&User {
                public_key: &public_key,
                name: "test-reader",
                permissions: &Permissions {
                    pub_: SubjectPermission {
                        allow: publish,
                        deny: Vec::new(),
                    },
                    sub: SubjectPermission {
                        allow: vec![format!("{inbox_prefix}.>")],
                        deny: Vec::new(),
                    },
                    resp: None,
                },
                expires_at: None,
            })
        };
        let old = sign(vec!["events.>".into()])?;
        let new = sign(vec!["events.>".into(), "$JS.API.STREAM.INFO.test".into()])?;
        let creds = nats::credentials(&old, &key)?;
        let (reused, refreshed) = issue_user(
            SignUser {
                org: "acme".parse()?,
                env: "dev".parse()?,
                purpose: UserPurpose::Cdc {
                    project: "billing".parse()?,
                },
                public_key: String::new(),
            },
            Some(creds.as_str()),
            async |request| {
                assert_eq!(request.public_key, public_key);
                Ok(SignedUser {
                    jwt: new.clone(),
                    inbox_prefix: inbox_prefix.clone(),
                })
            },
        )
        .await?;
        assert_eq!(reused, public_key);
        let refreshed = refreshed.context("return the new CDC credential for storage")?;
        assert_eq!(credential_key(&refreshed)?.public_key(), public_key);
        assert!(refreshed.lines().any(|line| line.trim() == new));
        Ok(())
    }
}
