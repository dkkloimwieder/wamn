//! NATS account and user requests to identity.

use std::path::Path;

use anyhow::Context as _;
use hyper::StatusCode;
use serde::{
    Deserialize, Serialize,
    de::{
        DeserializeOwned,
        value::{Error as ValueError, StrDeserializer},
    },
};
use url::Url;
use wamn_identity_protocol::issuer::IDENTITY_CA_PATH;
use wamn_identity_protocol::nats::{
    Account, ENSURE_ACCOUNT_PATH, EnsureAccount, SIGN_HOST_USER_PATH, SIGN_USER_PATH, SignHostUser,
    SignUser, SignedUser, UserRefusal,
};
use wamn_identity_protocol::wire::{IdentityRefusalCode, RefusalBody};

use super::{IdentityHttp, TOKEN_PATH, service_endpoint};

const MAX_RESPONSE_BYTES: usize = 8192;

/// The operation worker's client of identity's NATS signing authority.
pub struct NatsClient {
    http: IdentityHttp,
    accounts: Url,
    users: Url,
}

impl std::fmt::Debug for NatsClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("NatsClient").finish_non_exhaustive()
    }
}

impl NatsClient {
    /// Use the worker service account token file and identity server CA.
    pub fn new(endpoint: &str, ca: &Path, token: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            http: IdentityHttp::new(ca, token)?,
            accounts: service_endpoint(endpoint, ENSURE_ACCOUNT_PATH.trim_start_matches('/'))?,
            users: service_endpoint(endpoint, SIGN_USER_PATH.trim_start_matches('/'))?,
        })
    }

    /// Sign and push the environment account's current limits.
    pub async fn ensure_account(&self, request: &EnsureAccount) -> anyhow::Result<Account> {
        post(&self.http, &self.accounts, request).await
    }

    /// Sign the caller's public key for the requested user purpose and scope.
    pub async fn sign_user(&self, request: &SignUser) -> anyhow::Result<SignedUser> {
        post(&self.http, &self.users, request).await
    }
}

/// Create host NATS credentials using the projected service account token.
pub async fn host_user_credentials(endpoint: &str) -> anyhow::Result<(SignedUser, nkeys::KeyPair)> {
    let key = nkeys::KeyPair::new_user();
    let request = SignHostUser {
        public_key: key.public_key(),
    };
    let signed = async {
        let http = IdentityHttp::new(Path::new(IDENTITY_CA_PATH), Path::new(TOKEN_PATH))?;
        let url = service_endpoint(endpoint, SIGN_HOST_USER_PATH.trim_start_matches('/'))?;
        post::<SignedUser>(&http, &url, &request).await
    }
    .await
    .context("request scheduler NATS credentials")?;
    anyhow::ensure!(
        signed.inbox_prefix == wamn_registry::name::nats_user_inbox(&request.public_key),
        "identity returned an unexpected NATS inbox"
    );
    Ok((signed, key))
}

async fn post<T: DeserializeOwned>(
    http: &IdentityHttp,
    endpoint: &Url,
    request: &impl Serialize,
) -> anyhow::Result<T> {
    let mut response = http.post(endpoint, serde_json::to_vec(request)?).await?;
    let status = response.status();
    if endpoint.path().ends_with(SIGN_USER_PATH) {
        match status {
            StatusCode::FORBIDDEN => return Err(UserRefusal::Scope.into()),
            StatusCode::NOT_FOUND => return Err(UserRefusal::AccountMissing.into()),
            _ => (),
        }
    }
    anyhow::ensure!(
        matches!(status, StatusCode::OK | StatusCode::CONFLICT),
        "identity NATS request failed: {status}"
    );
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            chunk.len() <= MAX_RESPONSE_BYTES - body.len(),
            "identity NATS response exceeds the size limit"
        );
        body.extend_from_slice(&chunk);
    }
    if status == StatusCode::CONFLICT {
        if let Ok(RefusalBody { error }) = serde_json::from_slice::<RefusalBody<String>>(&body) {
            let code = IdentityRefusalCode::deserialize(StrDeserializer::<ValueError>::new(&error));
            if matches!(code, Ok(IdentityRefusalCode::NatsLimitsConflict)) {
                return Err(anyhow::Error::msg(error));
            }
        }
        anyhow::bail!("identity NATS request failed: {status}");
    }
    serde_json::from_slice(&body).map_err(|_| anyhow::anyhow!("invalid identity NATS response"))
}
