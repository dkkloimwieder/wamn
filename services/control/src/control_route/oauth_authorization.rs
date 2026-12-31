//! Authorization code exchange and encrypted, single-use PKCE state.

use std::sync::Arc;
use std::time::Duration;

use super::{
    Admission, ControlRoutes, Refusal, integration::bind_actor, invalid_input, oauth_state,
    parse_route,
};
use anyhow::Context as _;
use serde_json::{Value, json};
use wamn_routes::{
    HostAttachment, host_operations as routes,
    host_wire::{ConnectionFinishAuthorizationResult, DeclaredRefusal},
};

use sqlx::{Connection as _, PgConnection, postgres::PgConnectOptions};
use tokio::time::{Instant, sleep, timeout, timeout_at};
use url::Url;
use wamn_app::MAX_HOST_CALL_DURATION;
use zeroize::Zeroizing;

use super::oauth_authorization_store as store;
use crate::connections::project::{ConnectionRow, record_refusal};
use wamn_connection::connection_credentials::{decrypt_credential, read_encrypted_credential};
use wamn_connection::oauth_token::DEFAULT_TOKEN_LIFETIME;
use wamn_connection::project_connections::{
    ConnectionEvent, EventOutcome, EventType, OAUTH_LEASE_POLL_INTERVAL, OAuthLease,
    lock_active_generation, oauth_token_context,
};
use wamn_envelope::encryption::{Encrypted, Envelope, KmsLocation};
use wamn_http::{
    oauth::{self, CodeExchangeError},
    transport::HttpTransport,
};
use wamn_identity_protocol::PrincipalId;
use wamn_registry::{EnvName, OrgId, ProjectId};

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
    ) -> anyhow::Result<String> {
        let current = lock_active_generation(tx, self.connection)
            .await
            .context("authorization connection check failed")?;
        if current != Some(self.generation) {
            anyhow::bail!("connection changed during authorization");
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
        .context("authorization state write failed")?;
        ConnectionEvent {
            connection: self.connection,
            generation: self.generation,
            event_type: EventType::OAuthAuthorize,
            principal: Some(caller),
        }
        .append(tx, EventOutcome::Succeeded)
        .await
        .context("authorization event write failed")?;
        Ok(self.url)
    }
}

struct CallbackToken {
    encrypted: Encrypted,
    lifetime: Duration,
    received: Instant,
}

/// The console redirect address and optional Cloud KMS location.
#[derive(Debug)]
pub struct Authorization {
    redirect_uri: String,
    pub(super) kms: Option<crate::project_login::EnvironmentKms>,
    transport: HttpTransport,
}

impl Authorization {
    /// Configure one public HTTP origin, without accepting request headers as authority.
    pub fn new(origin: &str, kms: Option<KmsLocation>) -> anyhow::Result<Self> {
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
    ) -> anyhow::Result<PreparedAuthorization> {
        let state = oauth_state::issue(project, env);
        let (url, verifier) = oauth::authorize(
            &context.parameters["auth"],
            &self.redirect_uri,
            state.clone(),
        )
        .context("invalid authorization parameters")?;
        let verifier = Zeroizing::new(verifier);
        let encrypted = envelope
            .encrypt(verifier.as_bytes(), &store::verifier_context(&state))
            .await
            .context("authorization state encryption failed")?;
        Ok(PreparedAuthorization {
            url,
            state,
            connection: context.id,
            generation: context.active_generation,
            encrypted,
        })
    }

    async fn exchange(
        &self,
        envelope: &Envelope,
        mut database: PgConnection,
        finish: &mut Finish<'_>,
        context: &store::CallbackConnection,
        authorization: &store::LockedAuthorization,
    ) -> Result<CallbackToken, Refusal> {
        let id = context
            .credential_id
            .context("connection has no credential ID")?;
        let encrypted = read_encrypted_credential(&mut database, id)
            .await
            .context("read client credential")?
            .context("client credential unavailable")?;
        drop(database);
        let verifier = envelope
            .decrypt(
                &authorization.verifier,
                &store::verifier_context(&finish.state),
            )
            .await
            .map_err(|_| key_failure(&finish.env, "decrypt verifier"))?;
        let verifier = std::str::from_utf8(verifier.expose()).context("invalid PKCE verifier")?;
        let material = decrypt_saved_credential(&finish.env, envelope, id, &encrypted).await?;
        let code = finish
            .response
            .as_mut()
            .expect("provider refusal checked before lease");
        let token = oauth::exchange_code(
            &self.transport,
            &context.parameters,
            material.expose(),
            &self.redirect_uri,
            std::mem::take(code),
            verifier.to_owned(),
        )
        .await
        .map_err(|reason| exchange_failed(&reason))?;
        let received = Instant::now();
        let plaintext =
            Zeroizing::new(serde_json::to_vec(&token.token).context("token encoding failed")?);
        let encrypted = envelope
            .encrypt(&plaintext, &oauth_token_context(authorization.connection))
            .await
            .map_err(|_| key_failure(&finish.env, "encrypt token"))?;

        Ok(CallbackToken {
            encrypted,
            lifetime: token
                .expires_in
                .map_or(DEFAULT_TOKEN_LIFETIME, Duration::from_secs),
            received,
        })
    }
}

fn unknown() -> Refusal {
    DeclaredRefusal::AuthorizationUnknown {}.into()
}

fn exchange_failed(reason: &CodeExchangeError) -> Refusal {
    DeclaredRefusal::ExchangeFailed {
        reason: reason.as_str().into(),
    }
    .into()
}

fn local_failure(reason: &CodeExchangeError) -> Refusal {
    reason.warn();
    exchange_failed(reason)
}

pub(super) async fn decrypt_saved_credential(
    env: &EnvName,
    envelope: &Envelope,
    id: uuid::Uuid,
    encrypted: &Encrypted,
) -> Result<wamn_connection::connection_credentials::Secret, Refusal> {
    decrypt_credential(envelope, id, encrypted)
        .await
        .map_err(|error| {
            if error.is::<wamn_envelope::encryption::Error>() {
                key_failure(env, "decrypt credential")
            } else {
                Refusal::Failed(error)
            }
        })
}

fn key_failure(env: &EnvName, step: &'static str) -> Refusal {
    tracing::warn!(%env, step, "Connection environment key operation failed");
    key_unavailable()
}

pub(super) fn key_unavailable() -> Refusal {
    DeclaredRefusal::CredentialKeyUnavailable {
        field: json!("env"),
    }
    .into()
}

impl ControlRoutes<'_> {
    pub(super) async fn finish_authorization(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: Value,
    ) -> Result<Value, Refusal> {
        let finish = Finish::admit(self.logins.system(), attachment, *caller, payload).await?;
        let login = self.login(&finish.project, &finish.env).await?;
        let login = wamn_postgres::connect_options(login).await?;
        let result = finish
            .run(&login, self.oauth, async |env| {
                self.credential_envelope(env).await
            })
            .await?;
        Ok(routes::CONNECTION_FINISH_AUTHORIZATION
            .answer(result)
            .map_err(anyhow::Error::from)?)
    }
}

struct Finish<'a> {
    system: (&'a sqlx::PgPool, &'a OrgId),
    attachment: &'a HostAttachment,
    caller: PrincipalId,
    project: ProjectId,
    env: EnvName,
    state: String,
    response: Result<Zeroizing<String>, &'static str>,
}

impl<'a> Finish<'a> {
    async fn admit(
        system: (&'a sqlx::PgPool, &'a OrgId),
        attachment: &'a HostAttachment,
        caller: PrincipalId,
        payload: Value,
    ) -> Result<Self, Refusal> {
        let input = parse_route(&routes::CONNECTION_FINISH_AUTHORIZATION, payload)?;
        let (project, env) = oauth_state::target(&input.state).ok_or_else(unknown)?;
        let response = match (input.code, input.error) {
            (Some(code), None) if !code.is_empty() => Ok(Zeroizing::new(code)),
            (None, Some(error)) => Err([
                "invalid_request",
                "unauthorized_client",
                "access_denied",
                "unsupported_response_type",
                "invalid_scope",
                "server_error",
                "temporarily_unavailable",
            ]
            .into_iter()
            .find(|known| *known == error.as_str())
            .unwrap_or("other")),
            _ => return Err(invalid_input("code")),
        };
        let finish = Self {
            system,
            attachment,
            caller,
            project,
            env,
            state: input.state,
            response,
        };
        finish.check_admin().await?;
        Ok(finish)
    }

    async fn check_admin(&self) -> Result<(), Refusal> {
        let (pool, org) = self.system;
        let mut tx = wamn_identity::identity::transaction::read_pool(pool, &self.caller)
            .await
            .context("administrator check failed")?;
        let allowed = Admission::Envs(&self.project, &self.env, None)
            .allows(&mut tx, &self.caller, org)
            .await?;
        tx.commit().await.context("administrator check failed")?;
        if !allowed {
            return Err(DeclaredRefusal::PermissionDenied {
                operation: json!(self.attachment.operation.as_str()),
            }
            .into());
        }
        Ok(())
    }

    async fn run(
        mut self,
        login: &PgConnectOptions,
        oauth: Option<&Authorization>,
        envelope: impl AsyncFnOnce(&EnvName) -> Result<Arc<Envelope>, Refusal>,
    ) -> Result<ConnectionFinishAuthorizationResult, Refusal> {
        let mut database = callback_connection(login).await?;
        let (connection, generation) = store::find(&mut database, &self.state, self.caller)
            .await
            .context("authorization state read failed")?
            .ok_or_else(unknown)?;
        let event = ConnectionEvent {
            connection,
            generation,
            event_type: EventType::OAuthCallback,
            principal: Some(self.caller),
        };
        let prepared = timeout(MAX_HOST_CALL_DURATION, async {
            loop {
                if let Some(snapshot) = self.claim(&mut database).await? {
                    return Ok((database, snapshot));
                }
                drop(database);
                sleep(OAUTH_LEASE_POLL_INTERVAL).await;
                database = callback_connection(login).await?;
            }
        })
        .await
        .unwrap_or_else(|_| Err(local_failure(&CodeExchangeError::Busy)));
        let (database, (context, pending, lease)) = match prepared {
            Ok(snapshot) => snapshot,
            Err(error) => {
                record_callback_failure(login, &event, None, &error).await;
                return Err(error);
            }
        };
        let result = async {
            let token = timeout_at(lease.work_deadline(), async {
                let oauth = oauth.ok_or_else(key_unavailable)?;
                let envelope = envelope(&self.env).await?;
                oauth
                    .exchange(&envelope, database, &mut self, &context, &pending)
                    .await
            })
            .await
            .map_err(|_| local_failure(&CodeExchangeError::Timeout))??;
            self.publish(login, &event, &lease, &token).await
        }
        .await;
        if let Err(error) = result {
            record_callback_failure(login, &event, Some(&lease), &error).await;
            return Err(error);
        }
        Ok(ConnectionFinishAuthorizationResult {
            project: self.project.into(),
            env: self.env.into(),
            name: context.name,
        })
    }

    async fn claim(
        &self,
        database: &mut PgConnection,
    ) -> Result<
        Option<(
            store::CallbackConnection,
            store::LockedAuthorization,
            OAuthLease,
        )>,
        Refusal,
    > {
        let mut tx = database
            .begin()
            .await
            .context("callback transaction failed")?;
        // Generation writes lock the connection before deleting pending states.
        let context = store::lock_connection(&mut tx, &self.state, self.caller)
            .await
            .context("connection unavailable")?
            .ok_or_else(unknown)?;
        let pending = store::lock(&mut tx, &self.state, self.caller)
            .await
            .context("authorization state read failed")?
            .ok_or_else(unknown)?;
        if !pending.unexpired {
            return Err(unknown());
        }
        if context.active_generation != pending.generation
            || context.auth_type != "oauth2_authorization_code"
        {
            return Err(DeclaredRefusal::ConnectionChanged {}.into());
        }
        if let Err(error) = &self.response {
            tracing::warn!(oauth_error = *error, "OAuth authorization refused");
            return Err(DeclaredRefusal::ProviderRefused {
                error: (*error).into(),
            }
            .into());
        }
        let lease = OAuthLease::claim(&mut tx, pending.connection)
            .await
            .context("authorization lease claim failed")?;
        tx.commit().await.context("callback snapshot failed")?;
        Ok(lease.map(|lease| (context, pending, lease)))
    }

    async fn publish(
        &self,
        login: &PgConnectOptions,
        event: &ConnectionEvent,
        lease: &OAuthLease,
        token: &CallbackToken,
    ) -> Result<(), Refusal> {
        let mut database = callback_connection(login).await?;
        timeout_at(lease.work_deadline(), self.check_admin())
            .await
            .context("administrator check timed out before saving the token")??;
        let mut tx = database
            .begin()
            .await
            .context("callback transaction failed")?;
        bind_actor(&mut tx, self.attachment, &self.caller).await?;
        let current = lock_active_generation(&mut tx, event.connection)
            .await
            .context("connection unavailable")?
            .ok_or_else(unknown)?;
        if current != event.generation {
            return Err(DeclaredRefusal::ConnectionChanged {}.into());
        }
        let remaining =
            (token.lifetime.as_secs_f64() - token.received.elapsed().as_secs_f64()).max(0.0);
        if !lease
            .write_token(&mut tx, &token.encrypted, remaining)
            .await
            .context("token write failed")?
        {
            return Err(local_failure(&CodeExchangeError::Busy));
        }
        if !store::delete(&mut tx, &self.state, self.caller)
            .await
            .context("authorization state delete failed")?
        {
            return Err(unknown());
        }
        event
            .append(&mut tx, EventOutcome::Succeeded)
            .await
            .context("callback event write failed")?;
        tx.commit().await.context("callback commit failed")?;
        Ok(())
    }
}

async fn callback_connection(login: &PgConnectOptions) -> anyhow::Result<PgConnection> {
    wamn_postgres::connect(login.clone())
        .await
        .context("callback database unavailable")
}

async fn record_callback_failure(
    login: &PgConnectOptions,
    event: &ConnectionEvent,
    lease: Option<&OAuthLease>,
    error: &Refusal,
) {
    let outcome = match error {
        Refusal::Failed(_) => EventOutcome::Failed,
        Refusal::Declared(body) if matches!(**body, DeclaredRefusal::ExchangeFailed { .. }) => {
            EventOutcome::Failed
        }
        _ => EventOutcome::Refused,
    };
    let record = async {
        let mut database = callback_connection(login).await?;
        if let Some(lease) = lease {
            lease.record_failure(&mut database, event, outcome).await?;
        } else {
            record_refusal(event, &mut database, outcome).await;
        }
        Ok::<_, anyhow::Error>(())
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
