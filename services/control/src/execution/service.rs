//! Service administration selects one project database through its platform login.

use anyhow::Context as _;
use serde_json::Value;
use sqlx::Connection as _;
use std::time::Duration;
use wamn_identity::api_service;
use wamn_identity::identity::app::service;
use wamn_identity::service::{ServiceError, ServiceErrorType};
use wamn_identity_protocol::nats::{RevokeDevice, SignDevice, SignedDevice};
use wamn_identity_protocol::wire::PatResponse;
use wamn_identity_protocol::{PrincipalId, pat_prefix::PatPrefix};
use wamn_registry::platform_domain::PlatformDomain;
use wamn_registry::{EnvName, ProjectId, Triple};
use wamn_routes::host_operations as routes;
use wamn_routes::host_wire::{
    ApiServiceCreateRequest, ApiServiceCreateResult, CaptureGapCloseRequest, ConnectionAppRequest,
    EdgeDeviceCreateResult, EdgeDeviceListResult, EdgeDeviceRevokeRequest, PatIssueRequest,
    PatListRequest, PatListResult, ServicePrincipalCreateRequest, ServicePrincipalCreateResult,
    ServicePrincipalDisableResult, UserRoleGrantResult, UserRoleRevokeResult,
};

use super::Execution;
use crate::connections::project::{Administration, target_in};

pub(super) struct Device {
    pub(super) public_key: String,
    pub(super) allowed_apps: Vec<wamn_registry::AppName>,
}

pub(super) enum Request {
    CreateApiService(ApiServiceCreateRequest, Option<Device>),
    GrantApp(ConnectionAppRequest),
    RevokeApp(ConnectionAppRequest),
    ListDevices(CaptureGapCloseRequest),
    RevokeDevice(EdgeDeviceRevokeRequest),
    CreatePrincipal(ServicePrincipalCreateRequest),
    DisablePrincipal(PatListRequest),
    IssuePat(PatIssueRequest),
    ListPats(PatListRequest),
    RevokePat {
        project: String,
        env: String,
        prefix: PatPrefix,
    },
}

impl Request {
    pub(super) fn target(&self) -> (&str, &str) {
        match self {
            Self::GrantApp(request) | Self::RevokeApp(request) => (&request.project, &request.env),
            Self::ListDevices(request) => (request.project.as_str(), request.env.as_str()),
            Self::RevokeDevice(request) => (&request.project, &request.env),
            Self::CreateApiService(request, _) => (&request.project, &request.env),
            Self::CreatePrincipal(request) => (&request.project, &request.env),
            Self::DisablePrincipal(request) | Self::ListPats(request) => {
                (&request.project, &request.env)
            }
            Self::IssuePat(request) => (&request.project, &request.env),
            Self::RevokePat { project, env, .. } => (project, env),
        }
    }
}

impl Execution<'_> {
    pub(super) async fn service(
        &self,
        operation: &str,
        caller: &PrincipalId,
        project: ProjectId,
        env: EnvName,
        request: Request,
    ) -> anyhow::Result<Value> {
        let org = &self.handlers.org;
        wamn_registry::name::validate_project_env(org, &project, &env)?;
        let mut system =
            wamn_identity::identity::transaction::read_pool(&self.handlers.control, caller).await?;
        let triple = Triple::new(org.clone(), env, project);
        let instance = wamn_env::registry::deployment::instance_suffix(&mut system, &triple)
            .await?
            .context("the project deployment does not exist")?;
        let domain = if matches!(
            request,
            Request::CreateApiService(..) | Request::CreatePrincipal(_)
        ) {
            Some(service::platform_domain(&mut system).await?)
        } else {
            None
        };
        let target = if matches!(request, Request::CreateApiService(_, Some(_))) {
            Some(target_in(&mut system, org, Some(triple.env.as_str()), false).await?)
        } else {
            None
        };
        system.commit().await?;
        let identity = &self.handlers.identity;
        ProjectService {
            triple: &triple,
            operation,
            caller,
            domain: domain.as_ref(),
            target,
        }
        .run(
            request,
            || async {
                let login = self
                    .handlers
                    .logins
                    .login(&triple, &instance)
                    .await
                    .context("read the project's administration login")?;
                wamn_postgres::connect(login)
                    .await
                    .context("connect the project's administration login")
            },
            |request| async move { identity.sign_device(&request).await },
            |request| async move { identity.revoke_device(&request).await },
        )
        .await
    }
}

struct ProjectService<'a> {
    triple: &'a Triple,
    operation: &'a str,
    caller: &'a PrincipalId,
    domain: Option<&'a PlatformDomain>,
    target: Option<uuid::Uuid>,
}

enum Committed {
    Answer(Value),
    Sign(PatResponse, SignDevice),
    Revoke(RevokeDevice),
}

impl ProjectService<'_> {
    async fn run<C, S, R>(
        &self,
        request: Request,
        connect: impl Fn() -> C,
        sign: impl FnOnce(SignDevice) -> S,
        revoke: impl FnOnce(RevokeDevice) -> R,
    ) -> anyhow::Result<Value>
    where
        C: Future<Output = anyhow::Result<sqlx::PgConnection>>,
        S: Future<Output = anyhow::Result<SignedDevice>>,
        R: Future<Output = anyhow::Result<()>>,
    {
        let committed = self.commit(request, connect().await?).await?;
        self.finish(committed, connect, sign, revoke).await
    }

    async fn finish<C, S, R>(
        &self,
        committed: Committed,
        connect: impl FnOnce() -> C,
        sign: impl FnOnce(SignDevice) -> S,
        revoke: impl FnOnce(RevokeDevice) -> R,
    ) -> anyhow::Result<Value>
    where
        C: Future<Output = anyhow::Result<sqlx::PgConnection>>,
        S: Future<Output = anyhow::Result<SignedDevice>>,
        R: Future<Output = anyhow::Result<()>>,
    {
        let triple = self.triple;
        match committed {
            Committed::Answer(value) => Ok(value),
            Committed::Revoke(target) => {
                revoke(target).await?;
                Ok(routes::EDGE_DEVICE_REVOKE.answer(UserRoleRevokeResult { revoked: true })?)
            }
            Committed::Sign(token, request) => {
                let name = request.device.clone();
                let signed = sign(request).await?;
                // A revoke can commit while identity is publishing the account.
                let subject = api_service::subject(
                    api_service::Purpose::EdgeDevice,
                    &triple.org,
                    &triple.project,
                    &name,
                )?;
                let mut check = connect().await?;
                let active = service::active_service(&mut check, &subject).await?;
                check.close().await?;
                if active != Some(token.principal_id) {
                    revoke(device_target(triple, name)).await?;
                    return Err(ServiceError::refusal(
                        ServiceErrorType::NotFound("name"),
                        "device was disabled",
                    )
                    .into());
                }
                Ok(routes::EDGE_DEVICE_CREATE.answer(EdgeDeviceCreateResult {
                    service: token_result(token),
                    jwt: signed.jwt,
                })?)
            }
        }
    }

    async fn commit(
        &self,
        request: Request,
        mut project: sqlx::PgConnection,
    ) -> anyhow::Result<Committed> {
        let Self {
            triple,
            operation,
            caller,
            domain,
            target,
        } = *self;
        let mut transaction = project.begin().await?;
        if !matches!(request, Request::ListPats(_) | Request::ListDevices(_)) {
            wamn_postgres::bind_transaction_identity(
                &mut transaction,
                caller,
                "",
                "",
                Some(operation),
                None,
            )
            .await?;
        }
        let result = match request {
            Request::CreateApiService(request, device) => {
                let domain = domain.expect("service creation read the domain");
                let key = wamn_registry::project_env_key(&triple.org, &triple.project, &triple.env);
                let token = api_service::create(
                    &mut transaction,
                    &key,
                    domain,
                    &api_service::Request {
                        purpose: if device.is_some() {
                            api_service::Purpose::EdgeDevice
                        } else {
                            api_service::Purpose::Api
                        },
                        org: &triple.org,
                        project: &triple.project,
                        name: &request.name,
                        display_name: &request.display_name,
                        roles: &request.roles,
                        lifetime: Duration::from_secs(request.lifetime_seconds),
                    },
                )
                .await?;
                if let Some(Device {
                    public_key,
                    allowed_apps,
                }) = device
                {
                    Administration::new(&mut transaction)
                        .create_device(
                            &request.name,
                            token.principal_id,
                            target.expect("device creation read the environment target"),
                            &allowed_apps,
                        )
                        .await?;
                    transaction.commit().await?;
                    project.close().await?;
                    let expires_at =
                        chrono::DateTime::parse_from_rfc3339(&token.expires_at)?.timestamp();
                    return Ok(Committed::Sign(
                        token,
                        SignDevice {
                            env: triple.env.clone(),
                            project: triple.project.clone(),
                            device: request.name,
                            public_key,
                            expires_at,
                        },
                    ));
                }
                routes::API_SERVICE_CREATE.answer(token_result(token))?
            }
            Request::GrantApp(request) => {
                Administration::new(&mut transaction)
                    .change_app(&request.name, &request.app, true)
                    .await?;
                routes::CONNECTION_APP_GRANT.answer(UserRoleGrantResult { granted: true })?
            }
            Request::RevokeApp(request) => {
                Administration::new(&mut transaction)
                    .change_app(&request.name, &request.app, false)
                    .await?;
                routes::CONNECTION_APP_REVOKE.answer(UserRoleRevokeResult { revoked: true })?
            }
            Request::ListDevices(_) => routes::EDGE_DEVICE_LIST.answer(EdgeDeviceListResult {
                devices: Administration::new(&mut transaction).list_devices().await?,
            })?,
            Request::RevokeDevice(request) => {
                let subject = api_service::subject(
                    api_service::Purpose::EdgeDevice,
                    &triple.org,
                    &triple.project,
                    &request.name,
                )?;
                let principal = service::disable_by_subject(&mut transaction, &subject).await?;
                let mut database = Administration::new(&mut transaction);
                if let Some(row) = database.lock_connection(&request.name).await?
                    && row.integration_type == "edge"
                    && row.service_principal_id == uuid::Uuid::from(principal)
                    && row.state.active
                {
                    database.deactivate_connection(row.state.id).await?;
                }
                transaction.commit().await?;
                project.close().await?;
                return Ok(Committed::Revoke(device_target(triple, request.name)));
            }
            Request::CreatePrincipal(request) => {
                let domain = domain.expect("service creation read the domain");
                let principal = service::write_service(
                    &mut transaction,
                    domain,
                    &request.subject,
                    &request.display_name,
                )
                .await?;
                routes::SERVICE_PRINCIPAL_CREATE.answer(ServicePrincipalCreateResult {
                    principal_id: principal.to_string(),
                })?
            }
            Request::DisablePrincipal(request) => {
                let principal = request.principal_id;
                service::disable(&mut transaction, &principal).await?;
                Administration::new(&mut transaction)
                    .reject_device_user(principal, "edge_device")
                    .await?;
                routes::SERVICE_PRINCIPAL_DISABLE.answer(ServicePrincipalDisableResult {
                    principal_id: principal.to_string(),
                    status: "disabled".into(),
                })?
            }
            Request::ListPats(request) => routes::PAT_LIST.answer(PatListResult {
                pats: serde_json::to_value(
                    service::list(&mut transaction, &request.principal_id).await?,
                )?,
            })?,
            Request::IssuePat(request) => {
                let mut database = Administration::new(&mut transaction);
                database.lock_principal(request.principal_id).await?;
                database
                    .reject_device_user(request.principal_id, "edge_device_pat")
                    .await?;
                let token = service::issue(
                    &mut transaction,
                    &request.principal_id,
                    &request.label,
                    Duration::from_secs(request.lifetime_seconds),
                )
                .await?;
                routes::PAT_ISSUE.answer(token_result(token))?
            }
            Request::RevokePat { prefix, .. } => {
                service::revoke(&mut transaction, &prefix).await?;
                routes::PAT_REVOKE.answer(UserRoleRevokeResult { revoked: true })?
            }
        };
        transaction.commit().await?;
        Ok(Committed::Answer(result))
    }
}

fn device_target(triple: &Triple, device: String) -> RevokeDevice {
    RevokeDevice {
        project: triple.project.clone(),
        env: triple.env.clone(),
        device,
    }
}

fn token_result(token: PatResponse) -> ApiServiceCreateResult {
    ApiServiceCreateResult {
        principal_id: token.principal_id.to_string(),
        token: token.token,
        token_prefix: token.token_prefix.to_string(),
        created_at: token.created_at,
        expires_at: token.expires_at,
    }
}

#[cfg(test)]
mod tests;
