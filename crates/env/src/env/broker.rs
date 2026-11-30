//! Environment-owned NATS credentials and the environment's resolver account.

use std::path::Path;

use anyhow::Context as _;
use wamn_broker::nats::{CREDENTIALS_KEY, credentials_inbox};
use wamn_identity_client::{IDENTITY_CA, TOKEN_PATH, nats::NatsClient};
use wamn_identity_protocol::nats::{ENV_USERS, EnsureAccount, SignUser, UserPurpose, UserRefusal};
use wamn_registry::{EnvName, OrgId, Triple, name};
use zeroize::Zeroizing;

use super::Platform;

fn identity_client(issuer: &str) -> anyhow::Result<NatsClient> {
    NatsClient::new(issuer, Path::new(IDENTITY_CA), Path::new(TOKEN_PATH))
}

pub(super) async fn configure(
    platform: &Platform,
    org: &OrgId,
    env: &EnvName,
    count: u32,
) -> anyhow::Result<()> {
    let identity = identity_client(&platform.identity_issuer)?;
    set_limit(&identity, org, env, count).await?;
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
    remaining: u32,
) -> anyhow::Result<()> {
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
    let mut request = SignUser {
        org: org.clone(),
        env: env.clone(),
        purpose,
        public_key: String::new(),
    };
    if let Some(creds) = read_user(platform, secret, entry).await? {
        let inbox = credentials_inbox(&creds)?;
        let (_, public_key) = inbox
            .rsplit_once('.')
            .context("credentials have no NATS user key")?;
        request.public_key.push_str(public_key);
        match identity.sign_user(&request).await {
            Ok(_) => return Ok(request.public_key),
            Err(error) if error.downcast_ref::<UserRefusal>() == Some(&UserRefusal::Scope) => {
                // The previous key stays revoked after reactivation.
            }
            Err(error) => return Err(error),
        }
    }
    let key = nkeys::KeyPair::new_user();
    request.public_key = key.public_key();
    let signed = identity.sign_user(&request).await?;
    let creds = credentials(&key, &signed)?;
    platform
        .cluster
        .client
        .patch_namespaced_secret_data(&platform.cluster.namespace, secret, entry, creds.as_bytes())
        .await?;
    Ok(request.public_key)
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
