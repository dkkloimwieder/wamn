//! Native operation adapters. Route admission always precedes execution.

use serde_json::Value;
use wamn_app::native_routes::{Refusal, parse, parse_route};
use wamn_env::env::worker::{EnvOperation, Task};
use wamn_identity_protocol::PrincipalId;
use wamn_routes::host_wire::{
    AppDeployResult, DeclaredRefusal, EnvConfigureRequest, EnvOperationStatusRequest,
    EnvOperationStatusResult, ProjectEnvDeactivateRequest,
};
use wamn_routes::{HostAttachment, HostOperation, HostRouteAuthority, host_operations as routes};

use crate::control_route::{Admission, EnvTarget, invalid_input, operation_refusal};
use crate::platform_event::Command;

mod service;

#[derive(Debug)]
pub(crate) struct Execution<'a> {
    pub(crate) handlers: &'a crate::host_route::HostRouteHandlers,
}

enum Request {
    Configure(EnvConfigureRequest),
    Deactivate(ProjectEnvDeactivateRequest),
    EnvStatus(EnvOperationStatusRequest),
    Service(service::Request),
}

impl Request {
    fn target(&self) -> (&str, &str) {
        match self {
            Self::Configure(request) => (&request.project, &request.env),
            Self::Deactivate(request) => (&request.project, &request.env),
            Self::EnvStatus(request) => (request.project.as_str(), request.env.as_str()),
            Self::Service(request) => request.target(),
        }
    }
}

impl Execution<'_> {
    pub(crate) async fn require_active_env(
        &self,
        connection: &mut sqlx::PgConnection,
        env: &wamn_registry::EnvName,
    ) -> Result<(), Refusal> {
        match wamn_env::registry::deployment::env_active(connection, &self.handlers.org, env)
            .await
            .map_err(anyhow::Error::from)?
        {
            Some(true) => Ok(()),
            Some(false) => Err(DeclaredRefusal::InvalidInput {
                field: "env".into(),
                message: Some(wamn_env::env::worker::INACTIVE_ENV.into()),
            }
            .into()),
            None => Err(DeclaredRefusal::EnvNotFound {
                field: "env".into(),
            }
            .into()),
        }
    }

    /// Authorize the target, then decode and execute the route request.
    pub(crate) async fn execute(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: Value,
        command: Option<&Command>,
        authorize: impl AsyncFnOnce(Admission<'_>) -> Result<(), Refusal>,
        begin_command: impl AsyncFnOnce() -> Result<(), Refusal>,
    ) -> Result<Value, Refusal> {
        use service::Request as Service;

        let operation = attachment.route.operation;
        let target = match attachment.route.authority {
            HostRouteAuthority::ProjectAdmin => Some(parse::<EnvTarget>(&payload)?),
            HostRouteAuthority::OrgAdmin => None,
            _ => unreachable!("execution requires org or project administration"),
        };
        let admission = match (operation, &target) {
            (
                HostOperation::EnvOperationStatus | HostOperation::ProjectEnvDeactivate,
                Some(target),
            ) => Admission::OrgOrEnv(&target.project, &target.env),
            (_, Some(target)) => Admission::Envs(&target.project, &target.env, None),
            (_, None) => Admission::Org,
        };
        let authorization = match authorize(admission).await {
            Err(error) if command.is_none() => return Err(error),
            result => result,
        };

        let parsed = match operation {
            HostOperation::EnvConfigure => {
                parse_route(&routes::ENV_CONFIGURE, payload).map(Request::Configure)
            }
            HostOperation::ProjectEnvDeactivate => {
                parse_route(&routes::PROJECT_ENV_DEACTIVATE, payload).map(Request::Deactivate)
            }
            HostOperation::EnvOperationStatus => {
                parse_route(&routes::ENV_OPERATION_STATUS, payload).map(Request::EnvStatus)
            }
            HostOperation::ApiServiceCreate => parse_route(&routes::API_SERVICE_CREATE, payload)
                .map(|request| Service::CreateApiService(request, None))
                .map(Request::Service),
            HostOperation::EdgeDeviceCreate => parse_route(&routes::EDGE_DEVICE_CREATE, payload)
                .and_then(|request| {
                    if !wamn_identity::nats::is_user_public_key(&request.public_key) {
                        return Err(invalid_input("public_key"));
                    }
                    Ok(Request::Service(Service::CreateApiService(
                        request.service,
                        Some(service::Device {
                            public_key: request.public_key,
                            allowed_apps: request.allowed_apps,
                        }),
                    )))
                }),
            HostOperation::ConnectionAppGrant => {
                parse_route(&routes::CONNECTION_APP_GRANT, payload)
                    .map(Service::GrantApp)
                    .map(Request::Service)
            }
            HostOperation::ConnectionAppRevoke => {
                parse_route(&routes::CONNECTION_APP_REVOKE, payload)
                    .map(Service::RevokeApp)
                    .map(Request::Service)
            }
            HostOperation::EdgeDeviceList => parse_route(&routes::EDGE_DEVICE_LIST, payload)
                .map(Service::ListDevices)
                .map(Request::Service),
            HostOperation::EdgeDeviceRevoke => parse_route(&routes::EDGE_DEVICE_REVOKE, payload)
                .map(Service::RevokeDevice)
                .map(Request::Service),
            HostOperation::ServicePrincipalCreate => {
                parse_route(&routes::SERVICE_PRINCIPAL_CREATE, payload)
                    .map(Service::CreatePrincipal)
                    .map(Request::Service)
            }
            HostOperation::ServicePrincipalDisable => {
                parse_route(&routes::SERVICE_PRINCIPAL_DISABLE, payload)
                    .map(Service::DisablePrincipal)
                    .map(Request::Service)
            }
            HostOperation::PatIssue => parse_route(&routes::PAT_ISSUE, payload)
                .map(Service::IssuePat)
                .map(Request::Service),
            HostOperation::PatList => parse_route(&routes::PAT_LIST, payload)
                .map(Service::ListPats)
                .map(Request::Service),
            HostOperation::PatRevoke => parse_route(&routes::PAT_REVOKE, payload)
                .and_then(|request| {
                    Ok(Service::RevokePat {
                        prefix: request
                            .token_prefix
                            .parse()
                            .map_err(|_| invalid_input("token_prefix"))?,
                        project: request.project,
                        env: request.env,
                    })
                })
                .map(Request::Service),
            _ => {
                return Err(
                    anyhow::anyhow!("unknown control execution operation {operation:?}").into(),
                );
            }
        };
        if parsed.is_ok() {
            begin_command().await?;
        }
        authorization?;
        let request = parsed?;
        let (project, env) = if let Some(target) = target {
            (target.project, target.env)
        } else {
            let (project, env) = request.target();
            (
                project.parse().map_err(|_| invalid_input("project"))?,
                env.parse().map_err(|_| invalid_input("env"))?,
            )
        };

        let result = match request {
            Request::Configure(request) => {
                let mut connection = self
                    .handlers
                    .control
                    .acquire()
                    .await
                    .map_err(anyhow::Error::from)?;
                self.require_active_env(&mut connection, &env).await?;
                drop(connection);
                let app = request
                    .app
                    .map(|app| app.parse())
                    .transpose()
                    .map_err(anyhow::Error::from)?;
                let task = Task::Env {
                    operation: EnvOperation::Configure,
                    project,
                    env,
                    document: Some(request.document),
                    app,
                    data: false,
                    restore: None,
                };
                let result: AppDeployResult = serde_json::from_value(
                    self.operation_job(&task, command)
                        .await
                        .map_err(operation_refusal)?,
                )
                .map_err(anyhow::Error::from)?;
                routes::ENV_CONFIGURE
                    .answer(result)
                    .map_err(anyhow::Error::from)
            }
            Request::Deactivate(request) => {
                let task = Task::Env {
                    operation: EnvOperation::Deactivate,
                    project,
                    env,
                    document: None,
                    app: None,
                    data: request.data,
                    restore: None,
                };
                let result: AppDeployResult = serde_json::from_value(
                    self.operation_job(&task, command)
                        .await
                        .map_err(operation_refusal)?,
                )
                .map_err(anyhow::Error::from)?;
                routes::PROJECT_ENV_DEACTIVATE
                    .answer(result)
                    .map_err(anyhow::Error::from)
            }
            Request::EnvStatus(request) => {
                let result: EnvOperationStatusResult = serde_json::from_value(
                    self.env_status(&project, &env, &request.job)
                        .await
                        .map_err(operation_refusal)?,
                )
                .map_err(anyhow::Error::from)?;
                routes::ENV_OPERATION_STATUS
                    .answer(result)
                    .map_err(anyhow::Error::from)
            }
            Request::Service(request) => {
                self.service(attachment.operation.as_str(), caller, project, env, request)
                    .await
            }
        };
        result.map_err(operation_refusal)
    }
}
