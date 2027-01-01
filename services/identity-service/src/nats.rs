//! NATS resolver publication and the permission templates owned by identity.

use std::{collections::HashSet, io, num::NonZeroU32, path::PathBuf, sync::Weak, time::Duration};

use async_nats::{Client, ConnectOptions, ServerAddr, Subject, Subscriber};
use futures_util::StreamExt as _;
use http_body_util::Full;
use hyper::{Response, StatusCode, body::Bytes};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use tokio::sync::OnceCell;
use tracing::Instrument as _;
use wamn_identity::authentication_event::{Event, Outcome};
use wamn_identity::identity::nats as key_store;
use wamn_identity::nats::{self, Authority, Replies};
use wamn_identity::workload_identity;
use wamn_identity_protocol::nats::{
    Account, EnsureAccount, RefreshAccount, SIGN_DEVICE_PATH, SignHostUser, SignUser, SignedDevice,
    SignedUser, UserPurpose,
};
use wamn_identity_protocol::wire::IdentityRefusalCode;
use wamn_kubernetes::job::{ENV_OPERATION, RECOVER_OPERATION, credential_expiry};
use wamn_kubernetes_client::client::{KubernetesApi, ServiceAccountIdentity};
use wamn_registry::{EnvName, OrgId, name};

use crate::{IO_TIMEOUT, IdentityServiceError, Inner, refusal_response, response, unavailable};

const PLATFORM_NAMESPACE: &str = "platform";
const OPERATOR_SECRET: &str = "wamn-nats-operator";
const RUNTIME_OPERATOR_SECRET: &str = "wamn-nats-runtime-operator";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    url: String,
    tls_ca: PathBuf,
    file_store_bytes: i64,
    nats_members: NonZeroU32,
}

pub(super) struct State {
    authority: Authority,
    server: ServerAddr,
    options: ConnectOptions,
    client: OnceCell<Client>,
}

impl State {
    async fn client(&self) -> Result<&Client, async_nats::ConnectError> {
        self.client
            .get_or_try_init(|| self.options.clone().connect(self.server.clone()))
            .await
    }

    async fn subscribe_request(&self, subject: Subject, body: Bytes) -> Result<Subscriber, io::Error> {
        let client = self
            .client()
            .await
            .map_err(|_| io::Error::other("connect to NATS resolver failed"))?;
        let inbox = client.new_inbox();
        let subscription = client
            .subscribe(inbox.clone())
            .await
            .map_err(|_| io::Error::other("subscribe to NATS account replies failed"))?;
        client
            .publish_with_reply(subject, inbox, body)
            .await
            .map_err(|_| io::Error::other("send NATS account request failed"))?;
        Ok(subscription)
    }

    async fn request(
        &self,
        subject: String,
        body: &'static [u8],
        replies: Replies,
    ) -> Result<Vec<Bytes>, io::Error> {
        tokio::time::timeout(REQUEST_TIMEOUT, async {
            if matches!(replies, Replies::One) {
                let client = self
                    .client()
                    .await
                    .map_err(|_| io::Error::other("connect to NATS resolver failed"))?;
                return client
                    .request(subject, Bytes::from_static(body))
                    .await
                    .map(|message| vec![message.payload])
                    .map_err(|_| io::Error::other("request NATS account information failed"));
            }
            let mut subscription = self
                .subscribe_request(subject.into(), Bytes::from_static(body))
                .await?;
            let expected = self.authority.nats_members().get() as usize;
            let mut received = Vec::with_capacity(expected);
            let mut members = HashSet::with_capacity(expected);
            while received.len() < expected {
                let message = subscription.next().await.ok_or_else(|| {
                    io::Error::other("NATS monitoring subscription closed")
                })?;
                let reply: MemberReply = serde_json::from_slice(&message.payload)
                    .map_err(|_| io::Error::other("decode NATS monitoring reply failed"))?;
                if members.insert(reply.server.id) {
                    received.push(message.payload);
                }
            }
            Ok(received)
        })
        .await
        .map_err(|_| io::Error::other("NATS account information request timed out"))?
    }

    async fn publish_claim(&self, account: &str, jwt: String) -> Result<(), io::Error> {
        let expected = self.authority.nats_members().get() as usize;
        let mut acknowledged = HashSet::with_capacity(expected);
        let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
            let mut subscription = self
                .subscribe_request(nats::UPDATE_SUBJECT.into(), jwt.into())
                .await?;
            while acknowledged.len() < expected {
                let Some(message) = subscription.next().await else {
                    break;
                };
                if let Ok(reply) = serde_json::from_slice::<UpdateReply>(&message.payload)
                    && reply.error.is_none()
                    && reply
                        .data
                        .is_some_and(|data| data.code == 200 && data.account == account)
                {
                    acknowledged.insert(reply.server.id);
                }
            }
            Ok::<_, io::Error>(())
        })
        .await;
        if let Ok(result) = result {
            result?;
        }
        if acknowledged.len() < expected {
            return Err(io::Error::other(format!(
                "NATS account update received {} of {expected} member acknowledgments",
                acknowledged.len()
            )));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct MemberReply {
    server: Member,
}

#[derive(Deserialize)]
struct Member {
    id: String,
}

#[derive(Deserialize)]
struct UpdateReply {
    server: Member,
    data: Option<UpdateStatus>,
    error: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct UpdateStatus {
    #[serde(default)]
    account: String,
    code: u16,
}

pub(super) async fn start(
    db: &mut PgConnection,
    issuer: &str,
    envelope: &wamn_envelope::encryption::Envelope,
    api: Option<&KubernetesApi>,
    settings: Option<Settings>,
) -> Result<Option<State>, IdentityServiceError> {
    let Some(Settings {
        url,
        tls_ca,
        file_store_bytes,
        nats_members,
    }) = settings
    else {
        return Ok(None);
    };
    if file_store_bytes < 1 {
        return Err(IdentityServiceError::new(
            "NATS file store capacity must be positive",
        ));
    }
    let server: ServerAddr = url
        .parse()
        .map_err(|_| IdentityServiceError::new("invalid identity NATS URL"))?;
    if server.username().is_some() || server.password().is_some() {
        return Err(IdentityServiceError::new(
            "identity NATS URL must omit credentials",
        ));
    }
    let api = api.ok_or_else(|| IdentityServiceError::new("NATS bootstrap requires Kubernetes"))?;
    if api.namespace != PLATFORM_NAMESPACE {
        return Err(IdentityServiceError::new(
            "identity NATS bootstrap requires the platform namespace",
        ));
    }
    let bootstrap = key_store::bootstrap(db, issuer, envelope, file_store_bytes, nats_members)
        .await
        .map_err(|error| {
            tracing::error!(%error, "NATS bootstrap failed");
            IdentityServiceError::new("bootstrap NATS authority failed")
        })?;
    api.patch_secret_data(
        RUNTIME_OPERATOR_SECRET,
        "operator.creds",
        bootstrap.runtime_operator_creds.as_bytes(),
    )
    .await
    .map_err(|error| {
        tracing::error!(%error, "write runtime-operator NATS Secret failed");
        IdentityServiceError::new("write runtime-operator NATS Secret failed")
    })?;
    api.patch_secret_data(
        OPERATOR_SECRET,
        "operator.conf",
        bootstrap.operator_include.as_bytes(),
    )
    .await
    .map_err(|error| {
        tracing::error!(%error, "write NATS operator Secret failed");
        IdentityServiceError::new("write NATS operator Secret failed")
    })?;
    let options = ConnectOptions::new()
        .require_tls(true)
        .add_root_certificates(tls_ca)
        .custom_inbox_prefix(bootstrap.system_inbox)
        .request_timeout(Some(REQUEST_TIMEOUT))
        .max_reconnects(None)
        .retry_on_initial_connect()
        .credentials(&bootstrap.system_creds)
        .map_err(|_| IdentityServiceError::new("configure identity NATS credentials failed"))?;
    Ok(Some(State {
        authority: bootstrap.authority,
        server,
        options,
        client: OnceCell::new(),
    }))
}

pub(super) async fn ensure_account(
    inner: &Inner,
    mut client: PgConnection,
    mapping: &workload_identity::Env,
    account: &str,
    body: &[u8],
    event: &mut Event,
) -> Response<Full<Bytes>> {
    let Some(state) = &inner.nats else {
        return unavailable!("identity NATS signer is unavailable");
    };
    let Ok(request) = serde_json::from_slice::<EnsureAccount>(body) else {
        event.outcome = Some(Outcome::RequestInvalid);
        return invalid();
    };
    if !workload_identity::account_allowed(mapping, account, &request.org, &request.env) {
        return scope_refused(event);
    }
    let Ok(count) = i32::try_from(request.project_count) else {
        event.outcome = Some(Outcome::RequestInvalid);
        return invalid();
    };
    let deployed = key_store::project_count(&mut client, &mapping.org, &mapping.env, true).await;
    match deployed {
        Ok(deployed) if deployed == i64::from(count) => (),
        Ok(_) => return scope_refused(event),
        Err(error) => {
            tracing::warn!(%error, "read NATS project allocation failed");
            return unavailable();
        }
    }
    match publish_account(
        inner,
        state,
        client,
        &mapping.org,
        &mapping.env,
        Some(count),
    )
    .await
    {
        Ok(Some(public_key)) => json(&Account { public_key }),
        Ok(None) if count == 0 => json(&Account {
            public_key: String::new(),
        }),
        Ok(None) => unavailable!("NATS environment account is absent"),
        Err(error) if error.is_scope_refused() => scope_refused(event),
        Err(error) if error.is_limit_refused() => {
            tracing::warn!(error = ?error, "NATS environment limits refused");
            refusal_response(
                StatusCode::CONFLICT,
                IdentityRefusalCode::NatsLimitsConflict,
            )
        }
        Err(error) => signing_error(&error),
    }
}

pub(super) async fn change_device(
    inner: &Inner,
    client: PgConnection,
    org: &OrgId,
    route: &str,
    body: &[u8],
) -> Response<Full<Bytes>> {
    let change = if route == SIGN_DEVICE_PATH {
        serde_json::from_slice(body).map(key_store::DeviceChange::Sign)
    } else {
        serde_json::from_slice(body).map(key_store::DeviceChange::Revoke)
    };
    let Ok(change) = change else { return invalid() };
    let Some(state) = &inner.nats else {
        return unavailable();
    };
    match key_store::change_device(
        &state.authority,
        client,
        &inner.envelope,
        (&inner.issuer, org),
        change,
        |subject, body, replies| state.request(subject, body, replies),
        async |account, _, jwt| state.publish_claim(account, jwt).await,
    )
    .await
    {
        Ok(Some(jwt)) => json(&SignedDevice { jwt }),
        Ok(None) if route == SIGN_DEVICE_PATH => {
            response(StatusCode::NOT_FOUND, "application/json", Vec::new())
        }
        Ok(None) => json(&()),
        Err(error) if error.is_scope_refused() || error.is_invalid_user_key() => {
            super::users::forbidden()
        }
        Err(error) => signing_error(&error),
    }
}

pub(super) async fn refresh_account(
    inner: &Inner,
    client: PgConnection,
    org: &OrgId,
    body: &[u8],
) -> Response<Full<Bytes>> {
    let Ok(request) = serde_json::from_slice::<RefreshAccount>(body) else {
        return invalid();
    };
    if let Some(state) = &inner.nats {
        if let Err(error) = publish_account(inner, state, client, org, &request.env, None).await {
            return signing_error(&error);
        }
    } else {
        match key_store::account_needs_refresh(client, &inner.issuer, org, &request.env).await {
            Ok(false) => (),
            Ok(true) => return unavailable!("refresh NATS account without a signer failed"),
            Err(error) => return signing_error(&error),
        }
    }
    response(StatusCode::NO_CONTENT, "application/json", Vec::new())
}

pub(super) fn scope_refused(event: &mut Event) -> Response<Full<Bytes>> {
    event.outcome = Some(Outcome::EnvMismatch);
    super::users::forbidden()
}

async fn publish_account(
    inner: &Inner,
    state: &State,
    client: PgConnection,
    org: &OrgId,
    env: &EnvName,
    project_count: Option<i32>,
) -> Result<Option<String>, nats::Error> {
    key_store::ensure_env(
        &state.authority,
        client,
        &inner.envelope,
        (&inner.issuer, org, env),
        project_count,
        |subject, body, replies| state.request(subject, body, replies),
        async |account, issued_at, jwt| {
            tracing::info!(
                account_public_key = account,
                issued_at,
                "publish NATS account claim"
            );
            state
                .publish_claim(account, jwt)
                .instrument(tracing::info_span!(
                    "publish NATS account claim",
                    account_public_key = account,
                    issued_at
                ))
                .await
                .inspect_err(|error| tracing::warn!(%error, "publish NATS account failed"))
        },
    )
    .await
}

/// Apply operator SQL edits and retry pending account publications.
pub(super) async fn refresh_accounts(inner: Weak<Inner>) {
    loop {
        tokio::time::sleep(REFRESH_INTERVAL).await;
        let Some(inner) = inner.upgrade() else { return };
        let Some(state) = inner.nats.as_ref() else {
            return;
        };
        if let Err(error) = refresh_pending(&inner, state).await {
            tracing::warn!(error = ?error, "scan NATS account changes failed");
        }
    }
}

async fn refresh_pending(inner: &Inner, state: &State) -> Result<(), nats::Error> {
    let _permit = inner
        .request_permits
        .acquire()
        .await
        .map_err(|source| nats::Error::new("acquire NATS refresh permit", source))?;
    let connect = async || {
        crate::connect_database(&inner.connection)
            .await
            .map_err(|source| nats::Error::new("connect for NATS limit refresh", source))
    };
    let pending = {
        let mut db = crate::RequestConnection::acquire(&inner.pool)
            .await
            .map_err(|source| {
                nats::Error::new("acquire connection for NATS refresh scan", source)
            })?;
        let accounts = tokio::time::timeout(
            IO_TIMEOUT,
            key_store::accounts_to_refresh(db.as_mut(), &inner.issuer, &state.authority),
        )
        .await
        .map_err(|source| nats::Error::new("NATS refresh scan timed out", source))??;
        db.release();
        accounts
    };
    for (org, env) in pending {
        let org = org
            .parse()
            .map_err(|source| nats::Error::new("read NATS account org", source))?;
        let env = env
            .parse()
            .map_err(|source| nats::Error::new("read NATS account env", source))?;
        let result = tokio::time::timeout(
            IO_TIMEOUT,
            publish_account(inner, state, connect().await?.client, &org, &env, None),
        )
        .await
        .unwrap_or_else(|source| Err(nats::Error::new("NATS account refresh timed out", source)));
        if let Err(error) = result {
            tracing::warn!(%org, %env, error = ?error, "refresh NATS environment limits failed");
        }
    }
    Ok(())
}

pub(super) async fn sign_user(
    inner: &Inner,
    mut client: PgConnection,
    api: &KubernetesApi,
    mapping: &workload_identity::Env,
    account: &ServiceAccountIdentity,
    body: &[u8],
    event: &mut Event,
) -> Response<Full<Bytes>> {
    if inner.nats.is_none() {
        return unavailable!("identity NATS signer is unavailable");
    }
    let Ok(request) = serde_json::from_slice::<SignUser>(body) else {
        event.outcome = Some(Outcome::RequestInvalid);
        return invalid();
    };
    let project_active = if let Some(project) = workload_identity::project(&request.purpose) {
        match workload_identity::project_active(&mut client, mapping, project).await {
            Ok(active) => active,
            Err(error) => {
                tracing::warn!(%error, "read NATS workload project failed");
                return unavailable();
            }
        }
    } else {
        false
    };
    if !workload_identity::user_allowed(mapping, &account.name, &request, project_active) {
        return scope_refused(event);
    }
    if !nats::is_user_public_key(&request.public_key) {
        event.outcome = Some(Outcome::PublicKeyInvalid);
        return invalid();
    }
    let expires_at = match job_expiry(api, account, &request).await {
        Ok(Some(expiry)) => expiry,
        Ok(None) => return scope_refused(event),
        Err(error) => {
            tracing::warn!(%error, "read NATS workload Job failed");
            return unavailable();
        }
    };
    let inbox_prefix = name::nats_user_inbox(&request.public_key);
    let (name, permissions) = workload_identity::env_permissions(&request, &inbox_prefix);
    let user = nats::User {
        public_key: &request.public_key,
        name: &name,
        permissions: &permissions,
        expires_at,
    };
    let signed = key_store::env_user(
        client,
        &inner.envelope,
        &inner.issuer,
        (&account.namespace, &account.name),
        &request,
        &user,
    )
    .await;
    match signed {
        Ok(Some(jwt)) => signed_user(jwt, inbox_prefix, event),
        Ok(None) => {
            event.outcome = Some(Outcome::NatsAccountMissing);
            response(
                StatusCode::NOT_FOUND,
                "application/json",
                br#"{"error":"NATS environment account is absent"}"#.to_vec(),
            )
        }
        Err(error) if error.is_scope_refused() => scope_refused(event),
        Err(error) => credential_signing_error(&error, event),
    }
}

async fn job_expiry(
    api: &KubernetesApi,
    account: &ServiceAccountIdentity,
    request: &SignUser,
) -> Result<Option<Option<i64>>, wamn_kubernetes_client::Error> {
    let expiry = match &request.purpose {
        UserPurpose::Recovery { project } => {
            let coordinate = name::project_env_resource_name(&request.org, project, &request.env);
            credential_expiry(api, account, RECOVER_OPERATION, Some(&coordinate)).await?
        }
        UserPurpose::StreamAdmin => credential_expiry(api, account, ENV_OPERATION, None).await?,
        _ => return Ok(Some(None)),
    };
    Ok(expiry.map(Some))
}

pub(super) fn sign_host_user(
    inner: &Inner,
    pod: &str,
    body: &[u8],
    event: &mut Event,
) -> Response<Full<Bytes>> {
    let Some(state) = &inner.nats else {
        return unavailable!("identity NATS signer is unavailable");
    };
    let Ok(request) = serde_json::from_slice::<SignHostUser>(body) else {
        event.outcome = Some(Outcome::RequestInvalid);
        return invalid();
    };
    if !nats::is_user_public_key(&request.public_key) {
        event.outcome = Some(Outcome::PublicKeyInvalid);
        return invalid();
    }
    let inbox_prefix = name::nats_user_inbox(&request.public_key);
    let permissions = workload_identity::host_permissions(pod, &inbox_prefix);
    let user = nats::User {
        public_key: &request.public_key,
        name: pod,
        permissions: &permissions,
        expires_at: None,
    };
    match state.authority.platform_user(&user) {
        Ok(jwt) => signed_user(jwt, inbox_prefix, event),
        Err(error) => credential_signing_error(&error, event),
    }
}

fn signed_user(jwt: String, inbox_prefix: String, event: &mut Event) -> Response<Full<Bytes>> {
    let reply = json(&SignedUser { jwt, inbox_prefix });
    if reply.status().is_success() {
        event.outcome = Some(Outcome::Succeeded);
    }
    reply
}

fn credential_signing_error(error: &nats::Error, event: &mut Event) -> Response<Full<Bytes>> {
    event.outcome = Some(if error.is_invalid_user_key() {
        Outcome::PublicKeyInvalid
    } else if std::error::Error::source(error)
        .is_some_and(<dyn std::error::Error>::is::<sqlx::Error>)
    {
        Outcome::Unavailable
    } else {
        Outcome::SigningFailed
    });
    signing_error(error)
}

fn signing_error(error: &nats::Error) -> Response<Full<Bytes>> {
    if error.is_invalid_user_key() {
        return invalid();
    }
    tracing::error!(%error, "sign NATS claims failed");
    unavailable()
}

fn invalid() -> Response<Full<Bytes>> {
    response(
        StatusCode::BAD_REQUEST,
        "application/json",
        br#"{"error":"invalid NATS signing request"}"#.to_vec(),
    )
}

fn json(body: &impl Serialize) -> Response<Full<Bytes>> {
    serde_json::to_vec(body).map_or_else(
        |_| unavailable!("encode identity NATS response failed"),
        |body| response(StatusCode::OK, "application/json", body),
    )
}
