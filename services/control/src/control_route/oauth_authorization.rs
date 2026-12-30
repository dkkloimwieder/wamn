//! Authorization code exchange and encrypted, single-use PKCE state.

#[cfg(test)]
use std::sync::Arc;
use std::{fmt, time::Duration};

use sqlx::{Connection as _, PgConnection, postgres::PgConnectOptions};
use tokio::time::{Instant, sleep, timeout, timeout_at};
use url::Url;
use wamn_app::MAX_HOST_CALL_DURATION;
use zeroize::Zeroizing;

use super::oauth_authorization_store as store;
use super::oauth_state::{StateKey, VerifiedCallback};
use crate::connections::project::{ConnectionRow, record_refusal};
use wamn_connection::connection_credentials::{decrypt_credential, read_encrypted_credential};
use wamn_connection::oauth_token::DEFAULT_TOKEN_LIFETIME;
use wamn_connection::project_connections::{
    ConnectionEvent, EventOutcome, EventType, OAUTH_LEASE_POLL_INTERVAL, OAuthLease,
    lock_active_generation, oauth_token_context,
};
use wamn_envelope::encryption::{Encrypted, Envelope, KmsLocation};
use wamn_http::{oauth, transport::HttpTransport};
use wamn_identity_protocol::PrincipalId;
use wamn_registry::{EnvName, OrgId, ProjectId};

/// A refusal with a safe public reason. Sources never enter a callback page.
pub struct Error {
    pub reason: String,
    source: Option<anyhow::Error>,
}
impl Error {
    fn outcome(&self) -> EventOutcome {
        if self.source.is_some() {
            EventOutcome::Failed
        } else {
            EventOutcome::Refused
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthAuthorizationError")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(AsRef::as_ref)
    }
}
fn refused(reason: impl Into<String>) -> Error {
    Error {
        reason: reason.into(),
        source: None,
    }
}
fn unavailable() -> Error {
    refused("connection or authorization state unavailable")
}

async fn check_admin(
    (control, org): (&sqlx::PgPool, &OrgId),
    query: &VerifiedCallback,
    principal: &PrincipalId,
    deadline: Instant,
) -> Result<(), Error> {
    let check = async {
        let mut database = control.acquire().await?;
        wamn_identity::identity::control::is_project_admin(
            &mut database,
            principal,
            org,
            &query.project,
            &query.env,
        )
        .await
        .map_err(anyhow::Error::from)
    };
    let allowed = timeout_at(deadline, check)
        .await
        .map_err(anyhow::Error::from)
        .flatten()
        .map_err(|error| failed("administrator check failed", error))?;
    if allowed { Ok(()) } else { Err(unavailable()) }
}

fn failed(reason: &'static str, source: impl Into<anyhow::Error>) -> Error {
    Error {
        reason: reason.into(),
        source: Some(source.into()),
    }
}

pub(super) struct PreparedAuthorization {
    url: String,
    state: String,
    connection: uuid::Uuid,
    generation: i64,
    encrypted: Encrypted,
}

impl PreparedAuthorization {
    /// Store the state only if the connection still has the authorized generation.
    pub(super) async fn store(
        self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        caller: wamn_identity_protocol::PrincipalId,
    ) -> Result<String, Error> {
        let current = lock_active_generation(tx, self.connection)
            .await
            .map_err(|error| failed("authorization connection check failed", error))?;
        if current != Some(self.generation) {
            return Err(refused("connection changed during authorization"));
        }
        store::insert(
            tx,
            &self.state,
            self.connection,
            self.generation,
            &self.encrypted,
            caller,
        )
        .await
        .map_err(|error| failed("authorization state write failed", error))?;
        ConnectionEvent {
            connection: self.connection,
            generation: self.generation,
            event_type: EventType::OAuthAuthorize,
            principal: Some(caller),
        }
        .append(tx, EventOutcome::Succeeded)
        .await
        .map_err(|error| failed("authorization event write failed", error))?;
        Ok(self.url)
    }
}

struct CallbackToken {
    encrypted: Encrypted,
    lifetime: Duration,
    received: Instant,
}

/// The control host's public callback address and optional Cloud KMS location.
#[derive(Debug)]
pub struct Authorization {
    redirect_uri: String,
    pub(super) kms: Option<crate::project_login::EnvironmentKms>,
    transport: HttpTransport,
    pub(crate) state_key: StateKey,
}

impl Authorization {
    /// Configure one public HTTP origin, without accepting request headers as authority.
    pub fn new(
        origin: &str,
        kms: Option<KmsLocation>,
        state_key: Zeroizing<[u8; 32]>,
    ) -> anyhow::Result<Self> {
        let url = Url::parse(origin)?;
        anyhow::ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none(),
            "invalid control public origin"
        );
        Ok(Self {
            redirect_uri: format!("{}/oauth/callback", url.origin().ascii_serialization()),
            kms: kms.map(crate::project_login::EnvironmentKms::new),
            transport: HttpTransport::new()?,
            state_key: StateKey::new(state_key),
        })
    }

    /// The address that the administrator registers with the provider.
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Encrypt the verifier after the read transaction ends.
    pub(super) async fn prepare_authorization(
        &self,
        envelope: &Envelope,
        context: &ConnectionRow,
        project: &ProjectId,
        env: &EnvName,
    ) -> Result<PreparedAuthorization, Error> {
        let (state, signed) = self.state_key.issue(project, env);
        let (url, verifier) =
            oauth::authorize(&context.parameters["auth"], &self.redirect_uri, signed)
                .map_err(|error| failed("invalid authorization parameters", error))?;
        let verifier = Zeroizing::new(verifier);
        let encrypted = envelope
            .encrypt(verifier.as_bytes(), &store::verifier_context(&state))
            .await
            .map_err(|error| failed("authorization state encryption failed", error))?;
        Ok(PreparedAuthorization {
            url,
            state,
            connection: context.id,
            generation: context.active_generation,
            encrypted,
        })
    }

    /// Exchange the code outside SQL using the connection's shared OAuth lease.
    pub async fn callback(
        &self,
        system: (&sqlx::PgPool, &OrgId),
        login: &PgConnectOptions,
        mut database: PgConnection,
        envelope: &Envelope,
        mut query: VerifiedCallback,
    ) -> Result<(), Error> {
        let state = &query.payload;
        let code = match query.error.as_deref() {
            Some(error) => Err(refused(format!("provider refused authorization: {error}"))),
            None => query
                .code
                .take()
                .filter(|code| !code.is_empty())
                .map(Zeroizing::new)
                .ok_or_else(|| refused("missing authorization code")),
        };
        let pending = store::find(&mut database, state)
            .await
            .map_err(|error| failed("authorization state read failed", error))?;
        let Some((connection, generation, principal)) = pending else {
            return Err(unavailable());
        };
        let principal = principal.into();
        let event = ConnectionEvent {
            connection,
            generation,
            event_type: EventType::OAuthCallback,
            principal: Some(principal),
        };
        let code = match code {
            Ok(code) => code,
            Err(error) => {
                if let Some(error) = query.error.as_deref() {
                    let oauth_error = match error {
                        "invalid_request"
                        | "unauthorized_client"
                        | "access_denied"
                        | "unsupported_response_type"
                        | "invalid_scope"
                        | "server_error"
                        | "temporarily_unavailable" => error,
                        _ => "other",
                    };
                    tracing::warn!(oauth_error, "OAuth authorization refused");
                }
                record_refusal(&event, &mut database, EventOutcome::Refused).await;
                return Err(error);
            }
        };
        let deadline = Instant::now() + MAX_HOST_CALL_DURATION;
        if let Err(error) = check_admin(system, &query, &principal, deadline).await {
            record_refusal(&event, &mut database, error.outcome()).await;
            return Err(error);
        }
        let prepared = wait_for_callback_lease(login, database, state).await;
        let (database, context, authorization, lease) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                record_callback_failure(login, &event, None, &error).await;
                return Err(error);
            }
        };
        let result = async {
            let token = timeout_at(
                lease.work_deadline(),
                self.exchange(envelope, database, &code, &context, &authorization, state),
            )
            .await
            .map_err(|error| {
                tracing::warn!(category = "timeout", "OAuth authorization exchange failed");
                failed("authorization exchange timed out", error)
            })??;
            publish_callback(
                system,
                login,
                &query,
                &authorization,
                &event,
                &lease,
                &token,
            )
            .await
        }
        .await;
        if let Err(error) = &result {
            record_callback_failure(login, &event, Some(&lease), error).await;
        }
        result
    }

    async fn exchange(
        &self,
        envelope: &Envelope,
        mut database: PgConnection,
        code: &str,
        context: &store::CallbackConnection,
        authorization: &store::LockedAuthorization,
        state: &str,
    ) -> Result<CallbackToken, Error> {
        let id = context.credential_id.ok_or_else(|| {
            failed(
                "client credential unavailable",
                anyhow::anyhow!("connection has no credential ID"),
            )
        })?;
        let encrypted = read_encrypted_credential(&mut database, id)
            .await
            .map_err(|error| failed("client credential unavailable", error))?
            .ok_or_else(|| failed("client credential unavailable", sqlx::Error::RowNotFound))?;
        drop(database);
        let verifier = envelope
            .decrypt(&authorization.verifier, &store::verifier_context(state))
            .await
            .map_err(|error| failed("authorization state decryption failed", error))?;
        let verifier = std::str::from_utf8(verifier.expose())
            .map_err(|error| failed("invalid PKCE verifier", error))?;
        let material = decrypt_credential(envelope, id, &encrypted)
            .await
            .map_err(|error| failed("client credential unavailable", error))?;
        let token = oauth::exchange_code(
            &self.transport,
            &context.parameters,
            material.expose(),
            &self.redirect_uri,
            code.to_string(),
            verifier.to_owned(),
        )
        .await
        .map_err(|error| failed(error.reason, error))?;
        let received = Instant::now();
        let plaintext = Zeroizing::new(
            serde_json::to_vec(&token.token)
                .map_err(|error| failed("token encoding failed", error))?,
        );
        let encrypted = envelope
            .encrypt(&plaintext, &oauth_token_context(authorization.connection))
            .await
            .map_err(|error| failed("token encryption failed", error))?;

        Ok(CallbackToken {
            encrypted,
            lifetime: token
                .expires_in
                .map_or(DEFAULT_TOKEN_LIFETIME, Duration::from_secs),
            received,
        })
    }
}

async fn callback_connection(login: &PgConnectOptions) -> Result<PgConnection, Error> {
    wamn_postgres::connect(login.clone())
        .await
        .map_err(|error| failed("callback database unavailable", error))
}

async fn wait_for_callback_lease(
    login: &PgConnectOptions,
    mut database: PgConnection,
    state: &str,
) -> Result<
    (
        PgConnection,
        store::CallbackConnection,
        store::LockedAuthorization,
        OAuthLease,
    ),
    Error,
> {
    timeout(MAX_HOST_CALL_DURATION, async {
        loop {
            let snapshot = claim_callback(&mut database, state).await?;
            if let Some((context, authorization, lease)) = snapshot {
                return Ok((database, context, authorization, lease));
            }
            drop(database);
            sleep(OAUTH_LEASE_POLL_INTERVAL).await;
            database = callback_connection(login).await?;
        }
    })
    .await
    .map_err(|error| failed("authorization lease wait timed out", error))?
}

async fn claim_callback(
    database: &mut PgConnection,
    state: &str,
) -> Result<
    Option<(
        store::CallbackConnection,
        store::LockedAuthorization,
        OAuthLease,
    )>,
    Error,
> {
    let mut tx = database
        .begin()
        .await
        .map_err(|error| failed("callback transaction failed", error))?;
    // A generation write locks the connection before deleting pending states.
    let context = store::lock_connection(&mut tx, state)
        .await
        .map_err(|error| failed("connection unavailable", error))?
        .ok_or_else(unavailable)?;
    let authorization = store::lock(&mut tx, state)
        .await
        .map_err(|error| failed("authorization state read failed", error))?
        .ok_or_else(|| refused("unknown or replayed state"))?;
    if !authorization.unexpired {
        return Err(refused("expired state"));
    }
    if context.active_generation != authorization.generation {
        return Err(refused("connection generation changed"));
    }
    if context.auth_type != "oauth2_authorization_code" {
        return Err(refused("connection authentication type changed"));
    }
    let lease = OAuthLease::claim(&mut tx, authorization.connection)
        .await
        .map_err(|error| failed("authorization lease claim failed", error))?;
    tx.commit()
        .await
        .map_err(|error| failed("callback snapshot failed", error))?;
    Ok(lease.map(|lease| (context, authorization, lease)))
}

async fn publish_callback(
    system: (&sqlx::PgPool, &OrgId),
    login: &PgConnectOptions,
    query: &VerifiedCallback,
    authorization: &store::LockedAuthorization,
    event: &ConnectionEvent,
    lease: &OAuthLease,
    token: &CallbackToken,
) -> Result<(), Error> {
    let mut database = callback_connection(login).await?;
    check_admin(
        system,
        query,
        &authorization.principal,
        lease.work_deadline(),
    )
    .await?;
    let mut tx = database
        .begin()
        .await
        .map_err(|error| failed("callback transaction failed", error))?;
    wamn_postgres::bind_transaction_identity(
        &mut tx,
        &authorization.principal,
        "",
        "",
        Some("connection.oauth_callback"),
        None,
    )
    .await
    .map_err(|error| failed("callback identity failed", error))?;
    let current = lock_active_generation(&mut tx, authorization.connection)
        .await
        .map_err(|error| failed("connection unavailable", error))?;
    if current != Some(authorization.generation) {
        return Err(refused("connection generation changed"));
    }
    let remaining =
        (token.lifetime.as_secs_f64() - token.received.elapsed().as_secs_f64()).max(0.0);
    if !lease
        .write_token(&mut tx, &token.encrypted, remaining)
        .await
        .map_err(|error| failed("token write failed", error))?
    {
        return Err(refused("authorization lease expired"));
    }
    if !store::delete(&mut tx, &query.payload)
        .await
        .map_err(|error| failed("authorization state delete failed", error))?
    {
        return Err(refused("unknown or replayed state"));
    }
    event
        .append(&mut tx, EventOutcome::Succeeded)
        .await
        .map_err(|error| failed("callback event write failed", error))?;
    tx.commit()
        .await
        .map_err(|error| failed("callback commit failed", error))
}

async fn record_callback_failure(
    login: &PgConnectOptions,
    event: &ConnectionEvent,
    lease: Option<&OAuthLease>,
    error: &Error,
) {
    let outcome = error.outcome();
    let record = async {
        let mut database = callback_connection(login).await?;
        if let Some(lease) = lease {
            lease
                .record_failure(&mut database, event, outcome)
                .await
                .map_err(|error| failed("callback lease release failed", error))?;
        } else {
            record_refusal(event, &mut database, outcome).await;
        }
        Ok::<_, Error>(())
    };
    if !timeout(Duration::from_secs(1), record)
        .await
        .is_ok_and(|result| result.is_ok())
    {
        tracing::warn!("OAuth callback failure could not be recorded");
    }
}

#[cfg(test)]
mod tests;
