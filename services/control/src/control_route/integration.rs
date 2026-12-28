//! Connection administration against one selected project database.

use super::{ControlRoutes, Refusal};
use crate::connections::{
    administration::{self, ConnectionDetails, Outcome, WriteFields},
    project::{
        Administration, ConnectionRow, CopySource, configure_integration_type, copy_source,
        record_refusal,
    },
};
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection, Postgres, Transaction};
use std::sync::Arc;
use wamn_connection::administration::ConnectionError;
use wamn_connection::project_connections::{ConnectionEvent, EventOutcome, EventType};
use wamn_envelope::encryption::Envelope;
use wamn_identity_protocol::PrincipalId;
use wamn_registry::{EnvName, OrgId, ProjectId};
use wamn_routes::host_wire::DeclaredRefusal;
use wamn_routes::host_wire::{
    ConnectionAuthorizeResult, ConnectionEvent as WireEvent, ConnectionEventsResult,
    ConnectionGetResult, ConnectionListResult, ConnectionStatusResult, ConnectionSummary,
    ExternalSystemDeleteResult, ExternalSystemListResult, IntegrationTypeListResult,
};
use wamn_routes::{HostAttachment, HostOperation, host_operations as routes};

pub(crate) fn connection_refusal(error: ConnectionError) -> Refusal {
    let field = json!(error.field);
    Refusal::from(match error.code {
        "edge_required" => DeclaredRefusal::InvalidInput {
            field,
            message: Some("Only edge connections use app permissions".into()),
        },
        "edge_device" if error.field == "principal_id" => DeclaredRefusal::InvalidInput {
            field,
            message: Some("Use wamn edge-device revoke to disable a device".into()),
        },
        "edge_device" => DeclaredRefusal::InvalidInput {
            field,
            message: Some("Use wamn edge-device to manage edge connections".into()),
        },
        "connection_inactive" => DeclaredRefusal::ConnectionInactive { field },
        "credential_key_unavailable" => {
            tracing::warn!(%error, "connection credential encryption failed");
            DeclaredRefusal::CredentialKeyUnavailable { field }
        }
        "immutable_field" => DeclaredRefusal::ImmutableField { field },
        "invalid_input" => DeclaredRefusal::InvalidInput {
            field,
            message: None,
        },
        "not_found" => DeclaredRefusal::NotFound { field },
        "referenced" => DeclaredRefusal::Referenced { field },
        "unsupported_auth_type" => DeclaredRefusal::UnsupportedAuthType { field },
        "local_only_connection_requires_local_target" => {
            DeclaredRefusal::LocalOnlyConnectionRequiresLocalTarget {
                field,
                reason: json!(error.reason()),
            }
        }
        "ipv6_authority_not_supported" => DeclaredRefusal::Ipv6AuthorityNotSupported {
            field,
            reason: json!(error.reason()),
        },
        _ => return Refusal::Failed(error.into()),
    })
}

impl ControlRoutes<'_> {
    pub(super) async fn integration_administration(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: Value,
    ) -> Result<Value, Refusal> {
        let mut writer = self.writer.lock().await?;
        let operation = attachment.route.operation;
        let target = administration::request_target(operation, payload)?;
        let mut authorized = self
            .begin_in(
                &mut writer,
                attachment,
                caller,
                match &target.env {
                    Some(env) => {
                        super::Admission::Envs(&target.project, env, target.source_env.as_ref())
                    }
                    None => super::Admission::Any(&target.project),
                },
            )
            .await?;
        if operation == HostOperation::IntegrationTypeList {
            let result = configure_integration_type(
                &mut authorized,
                self.org,
                operation.name(),
                &json!({"project": target.project}),
            )
            .await
            .map_err(anyhow::Error::from)?;
            authorized.commit().await.map_err(anyhow::Error::from)?;
            drop(writer);
            let result: IntegrationTypeListResult =
                serde_json::from_value(result).map_err(anyhow::Error::from)?;
            return Ok(routes::INTEGRATION_TYPE_LIST
                .answer(result)
                .map_err(anyhow::Error::from)?);
        }
        let env = target.env.as_ref().ok_or_else(|| {
            Refusal::from(DeclaredRefusal::InvalidInput {
                field: json!("env"),
                message: None,
            })
        })?;
        authorized.commit().await.map_err(anyhow::Error::from)?;
        drop(writer);
        let source = if operation == HostOperation::ConnectionCopy {
            let source_env = target.source_env.as_ref().expect("validated source env");
            let login = self.login(&target.project, source_env).await?;
            let mut client = wamn_postgres::connect(login).await?;
            let mut source =
                wamn_identity::identity::transaction::read_connection(&mut client, caller)
                    .await
                    .map_err(anyhow::Error::from)?;
            let row = copy_source(&mut source, target.name.as_deref().expect("validated name"))
                .await
                .map_err(connection_refusal)?;
            source.rollback().await.map_err(anyhow::Error::from)?;
            row
        } else {
            None
        };
        let login = self.login(&target.project, env).await?;
        let mut client = wamn_postgres::connect(login).await?;
        let mut event = None;
        let result = async {
            let outcome = ProjectOperation {
                attachment,
                caller,
                org: self.org,
                env,
                name: target.name,
                before: target.before,
                write: target.write,
            }
            .execute(&mut client, self.control, source, &mut event, async || {
                self.credential_envelope(env).await
            })
            .await?;

            let value = match outcome {
                Outcome::Events {
                    events,
                    next_before,
                } => routes::CONNECTION_EVENTS.answer(ConnectionEventsResult {
                    events: events
                        .into_iter()
                        .map(|row| WireEvent {
                            id: row.id,
                            generation: row.generation,
                            principal_id: row.principal_id,
                            occurred_at: row.occurred_at,
                            event_type: row.event_type,
                            outcome: row.outcome,
                        })
                        .collect(),
                    next_before,
                }),
                Outcome::Connection(details) => {
                    let connection = summary(details, self.org, &target.project, env);
                    if operation == HostOperation::ConnectionGet {
                        let redirect_uri = if connection.auth_type == "oauth2_authorization_code" {
                            Some(self.oauth()?.redirect_uri().to_owned())
                        } else {
                            None
                        };
                        routes::CONNECTION_GET.answer(ConnectionGetResult {
                            connection,
                            redirect_uri,
                        })
                    } else {
                        match operation {
                            HostOperation::ConnectionWrite => {
                                routes::CONNECTION_WRITE.answer(connection)
                            }
                            HostOperation::ConnectionCopy => {
                                routes::CONNECTION_COPY.answer(connection)
                            }
                            HostOperation::ConnectionSetCredential => {
                                routes::CONNECTION_SET_CREDENTIAL.answer(connection)
                            }
                            _ => {
                                return Err(Refusal::Failed(anyhow::anyhow!(
                                    "unexpected connection result for {}",
                                    operation.name()
                                )));
                            }
                        }
                    }
                }
                Outcome::List(details) => routes::CONNECTION_LIST.answer(ConnectionListResult {
                    connections: details
                        .into_iter()
                        .map(|details| summary(details, self.org, &target.project, env))
                        .collect(),
                }),
                Outcome::Authorize(row) => {
                    let oauth = self.oauth()?;
                    let local;
                    let envelope = if let Some(envelope) = oauth.shared_envelope() {
                        envelope
                    } else {
                        let namespace = self.logins.namespace(env).await?;
                        local = self.logins.oauth_key(&namespace).await?;
                        &local
                    };
                    let authorization = oauth
                        .prepare_authorization(envelope, &row, &target.project, env)
                        .await
                        .map_err(|error| Refusal::Failed(error.into()))?;
                    let mut project = begin_project_write(&mut client, self.org, env).await?;
                    bind_actor(&mut project, attachment, caller).await?;
                    let authorization_url = authorization
                        .store(&mut project, *caller)
                        .await
                        .map_err(|error| Refusal::Failed(error.into()))?;
                    event = None;
                    project.commit().await.map_err(anyhow::Error::from)?;
                    routes::CONNECTION_AUTHORIZE
                        .answer(ConnectionAuthorizeResult { authorization_url })
                }
                Outcome::Test(_) => unreachable!("connection.test routes to candidate health"),
                Outcome::Deactivated {
                    id,
                    name,
                    principal_id,
                } => routes::CONNECTION_DEACTIVATE.answer(ConnectionStatusResult {
                    id: id.to_string(),
                    name,
                    env: env.to_string(),
                    principal_id: principal_id.to_string(),
                }),
                Outcome::Other(value) => match operation {
                    HostOperation::ConnectionActivate => {
                        let result: ConnectionStatusResult =
                            serde_json::from_value(value).map_err(anyhow::Error::from)?;
                        routes::CONNECTION_ACTIVATE.answer(result)
                    }
                    HostOperation::ExternalSystemList => {
                        let result: ExternalSystemListResult =
                            serde_json::from_value(value).map_err(anyhow::Error::from)?;
                        routes::EXTERNAL_SYSTEM_LIST.answer(result)
                    }
                    HostOperation::ExternalSystemWrite | HostOperation::ExternalSystemDelete => {
                        let result: ExternalSystemDeleteResult =
                            serde_json::from_value(value).map_err(anyhow::Error::from)?;
                        if operation == HostOperation::ExternalSystemWrite {
                            routes::EXTERNAL_SYSTEM_WRITE.answer(result)
                        } else {
                            routes::EXTERNAL_SYSTEM_DELETE.answer(result)
                        }
                    }
                    _ => {
                        return Err(Refusal::Failed(anyhow::anyhow!(
                            "unexpected connection result for {}",
                            operation.name()
                        )));
                    }
                },
            };
            Ok(value.map_err(anyhow::Error::from)?)
        }
        .await;
        if let (Some(event), Err(error)) = (event, &result) {
            let outcome = match error {
                Refusal::Declared(refusal) => {
                    if matches!(
                        refusal.as_ref(),
                        DeclaredRefusal::DeploymentInProgress { .. }
                    ) {
                        return result;
                    }
                    EventOutcome::Refused
                }
                _ => EventOutcome::Failed,
            };
            record_refusal(&event, &mut client, outcome).await;
        }
        result
    }

    pub(super) async fn credential_envelope(
        &self,
        env: &EnvName,
    ) -> Result<Arc<Envelope>, Refusal> {
        let unavailable = || {
            Refusal::from(DeclaredRefusal::CredentialKeyUnavailable {
                field: json!("env"),
            })
        };
        let oauth = self.oauth.ok_or_else(unavailable)?;
        if let Some(envelope) = oauth.shared_envelope() {
            return Ok(Arc::clone(envelope));
        }
        let namespace = self.logins.namespace(env).await?;
        self.logins
            .oauth_key(&namespace)
            .await
            .map(Arc::new)
            .map_err(|error| {
                tracing::warn!(%error, %env, "environment credential key unavailable");
                unavailable()
            })
    }

    fn oauth(&self) -> Result<&super::oauth_authorization::Authorization, Refusal> {
        self.oauth
            .ok_or_else(|| Refusal::Failed(anyhow::anyhow!("OAuth authorization unavailable")))
    }
}

/// An authorized connection operation against an open project connection.
pub(crate) struct ProjectOperation<'a> {
    pub(crate) attachment: &'a HostAttachment,
    pub(crate) caller: &'a PrincipalId,
    pub(crate) org: &'a OrgId,
    pub(crate) env: &'a EnvName,
    pub(crate) name: Option<String>,
    pub(crate) before: Option<String>,
    pub(crate) write: WriteFields,
}

impl ProjectOperation<'_> {
    pub(crate) async fn execute<'connection>(
        self,
        client: &mut PgConnection,
        system: impl Acquire<'connection, Database = Postgres> + Send,
        source: Option<CopySource>,
        event: &mut Option<ConnectionEvent>,
        envelope: impl AsyncFnOnce() -> Result<Arc<Envelope>, Refusal>,
    ) -> Result<Outcome, Refusal> {
        let Self {
            attachment,
            caller,
            org,
            env,
            name,
            before,
            write,
        } = self;
        let operation = attachment.route.operation;
        let facts = administration::read_system_facts(
            system,
            client,
            *caller,
            org,
            env,
            operation,
            write.lookup(name.as_deref()),
        )
        .await;
        let mut project = if attachment.route.type_.is_read() {
            sqlx::Connection::begin(client)
                .await
                .map_err(anyhow::Error::from)?
        } else {
            begin_project_write(client, org, env).await?
        };
        bind_actor(&mut project, attachment, caller).await?;
        let event_type = match operation {
            HostOperation::ConnectionActivate => Some(EventType::Activate),
            HostOperation::ConnectionDeactivate => Some(EventType::Deactivate),
            HostOperation::ConnectionSetCredential => Some(EventType::CredentialChange),
            HostOperation::ConnectionWrite if write.credential.is_some() => {
                Some(EventType::CredentialChange)
            }
            HostOperation::ConnectionAuthorize => Some(EventType::OAuthAuthorize),
            _ => None,
        };
        if let Some(event_type) = event_type {
            let row = sqlx::query_as(
                "SELECT id, active_generation FROM platform.connection
                 WHERE name=$1 FOR NO KEY UPDATE",
            )
            .bind(name.as_deref())
            .fetch_optional(&mut *project)
            .await
            .map_err(anyhow::Error::from)?;
            *event = row.map(|(connection, generation)| ConnectionEvent {
                connection,
                generation,
                event_type,
                principal: Some(*caller),
            });
        }
        let mut facts = facts.map_err(connection_refusal)?;
        let mut database = Administration::new(&mut project);
        if matches!(
            operation,
            HostOperation::ConnectionWrite
                | HostOperation::ConnectionCopy
                | HostOperation::ConnectionSetCredential
                | HostOperation::ConnectionActivate
        ) {
            let has_credential = write.credential.is_some();
            let mut write = administration::prepare_write(
                &mut database,
                operation,
                name.expect("connection writes name a connection"),
                write,
                &mut facts,
                source,
            )
            .await
            .map_err(connection_refusal)?;
            project.rollback().await.map_err(anyhow::Error::from)?;

            let encrypted = if has_credential {
                write
                    .encrypt_credential(envelope().await?.as_ref())
                    .await
                    .map_err(connection_refusal)?
            } else {
                None
            };
            let mut project = begin_project_write(client, org, env).await?;
            bind_actor(&mut project, attachment, caller).await?;
            let mut database = Administration::new(&mut project);
            let outcome = write
                .publish(&mut database, env, &mut facts, encrypted.as_ref())
                .await
                .map_err(connection_refusal)?;
            *event = None;
            project.commit().await.map_err(anyhow::Error::from)?;
            Ok(outcome)
        } else {
            let outcome = administration::configure(
                &mut database,
                &facts,
                operation,
                name.as_deref(),
                before.as_deref(),
            )
            .await
            .map_err(connection_refusal)?;
            if matches!(outcome, Outcome::Authorize(_)) {
                project.rollback().await.map_err(anyhow::Error::from)?;
            } else {
                *event = None;
                project.commit().await.map_err(anyhow::Error::from)?;
            }
            Ok(outcome)
        }
    }
}

/// Begin a project write unless a deployment holds the environment lock.
async fn begin_project_write<'connection>(
    client: &'connection mut PgConnection,
    org: &OrgId,
    env: &EnvName,
) -> Result<Transaction<'connection, Postgres>, Refusal> {
    let mut transaction = sqlx::Connection::begin(client)
        .await
        .map_err(anyhow::Error::from)?;
    let held: bool = sqlx::query_scalar(wamn_postgres::ENV_TRANSACTION_LOCK_SQL)
        .bind(org.as_str())
        .bind(env.as_str())
        .fetch_one(&mut *transaction)
        .await
        .map_err(anyhow::Error::from)?;
    if !held {
        let _ = transaction.rollback().await;
        return Err(DeclaredRefusal::DeploymentInProgress {
            field: json!("env"),
        }
        .into());
    }
    Ok(transaction)
}

async fn bind_actor(
    project: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    attachment: &HostAttachment,
    caller: &PrincipalId,
) -> Result<(), Refusal> {
    wamn_postgres::bind_transaction_identity(
        project,
        caller,
        "",
        "",
        Some(attachment.operation.as_str()),
        None,
    )
    .await
    .map_err(anyhow::Error::from)?;
    Ok(())
}

fn summary(
    details: ConnectionDetails,
    org: &wamn_registry::OrgId,
    project: &ProjectId,
    env: &EnvName,
) -> ConnectionSummary {
    let ConnectionDetails {
        row,
        versions,
        deprecated_fields,
    } = details;
    let ConnectionRow {
        log_level,
        log_payload,
        id,
        name,
        integration_type,
        auth_type,
        external_system_id,
        target_id,
        authority,
        active_generation,
        service_principal_id,
        active,
        parameters,
        credential_created_at,
        credential_created_by,
        refresh_status,
        expires_at,
    } = row;
    ConnectionSummary {
        log_level,
        log_payload,
        id: id.to_string(),
        name,
        org: org.to_string(),
        project: project.to_string(),
        env: env.to_string(),
        integration_type,
        auth_type,
        external_system_id: external_system_id.map(|id| id.to_string()),
        target_id: target_id.to_string(),
        authority,
        active_generation,
        service_principal_id: service_principal_id.to_string(),
        status: if active { "active" } else { "disabled" }.to_owned(),
        parameters,
        credential_created_at,
        credential_created_by: credential_created_by.map(|id| id.to_string()),
        refresh_status,
        expires_at,
        versions,
        deprecated_fields,
    }
}

#[cfg(test)]
pub(crate) async fn start_pending_authorization(
    client: &mut PgConnection,
    envelope: &Envelope,
    row: &ConnectionRow,
    caller: PrincipalId,
) -> anyhow::Result<()> {
    let oauth = super::oauth_authorization::Authorization::new(
        "https://control.example.invalid",
        None,
        zeroize::Zeroizing::new([4; 32]),
    )?;
    let prepared = oauth
        .prepare_authorization(envelope, row, &"billing".parse()?, &"dev".parse()?)
        .await?;
    let mut tx = wamn_postgres::provisioning_transaction::provisioning_transaction(client).await?;
    prepared.store(&mut tx, caller).await?;
    tx.commit().await?;
    Ok(())
}
