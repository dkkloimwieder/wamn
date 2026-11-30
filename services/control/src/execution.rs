//! Native operation adapters. Route admission always precedes execution.

use serde::Deserialize as _;
use serde_json::Value;
use wamn_app::native_routes::DeliveryError;
use wamn_env::env::worker::{EnvOperation, Task};
use wamn_identity_protocol::PrincipalId;
use wamn_registry::ProjectId;
use wamn_routes::host_wire::{
    AppDeployResult, EnvConfigureRequest, EnvOperationStatusRequest, EnvOperationStatusResult,
    ProjectEnvDeactivateRequest,
};
use wamn_routes::{HostAttachment, HostOperation, HostRouteAuthority, host_operations as routes};

use crate::control_route::{ProjectTarget, decode_route, operation_refusal};
use crate::platform_event::Command;
use wamn_app::native_routes::Refusal;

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
    /// Authorize the target, then decode and execute the route request.
    pub(crate) async fn execute(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: Value,
        command: Option<&Command>,
        authorize: impl AsyncFnOnce(Option<&ProjectId>) -> Result<(), Refusal>,
        begin_command: impl AsyncFnOnce() -> Result<(), Refusal>,
    ) -> Result<Value, Refusal> {
        use service::Request as Service;

        let authorized_target = match attachment.route.authority {
            HostRouteAuthority::ProjectAdmin => Some(
                ProjectTarget::deserialize(&payload)
                    .map_err(|_| Refusal::Delivery(DeliveryError::InvalidPayload))?,
            ),
            HostRouteAuthority::OrgAdmin => None,
            _ => unreachable!("execution requires org or project administration"),
        };
        let authorization =
            match authorize(authorized_target.as_ref().map(|target| &target.project)).await {
                Err(error) if command.is_none() => return Err(error),
                result => result,
            };

        let operation = attachment.route.operation;
        let parsed = match operation {
            HostOperation::EnvConfigure => {
                decode_route(&routes::ENV_CONFIGURE, payload).map(Request::Configure)
            }
            HostOperation::ProjectEnvDeactivate => {
                decode_route(&routes::PROJECT_ENV_DEACTIVATE, payload).map(Request::Deactivate)
            }
            HostOperation::EnvOperationStatus => {
                decode_route(&routes::ENV_OPERATION_STATUS, payload).map(Request::EnvStatus)
            }
            HostOperation::ApiServiceCreate => decode_route(&routes::API_SERVICE_CREATE, payload)
                .map(Service::CreateApiService)
                .map(Request::Service),
            HostOperation::ServicePrincipalCreate => {
                decode_route(&routes::SERVICE_PRINCIPAL_CREATE, payload)
                    .map(Service::CreatePrincipal)
                    .map(Request::Service)
            }
            HostOperation::ServicePrincipalDisable => {
                decode_route(&routes::SERVICE_PRINCIPAL_DISABLE, payload)
                    .map(Service::DisablePrincipal)
                    .map(Request::Service)
            }
            HostOperation::PatIssue => decode_route(&routes::PAT_ISSUE, payload)
                .map(Service::IssuePat)
                .map(Request::Service),
            HostOperation::PatList => decode_route(&routes::PAT_LIST, payload)
                .map(Service::ListPats)
                .map(Request::Service),
            HostOperation::PatRevoke => decode_route(&routes::PAT_REVOKE, payload)
                .map(Service::RevokePat)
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
        let (project, env) = request.target();
        let (project, authorized_env) = match authorized_target {
            Some(target) => (target.project, target.env),
            None => (project.parse().map_err(anyhow::Error::from)?, None),
        };
        let env = match authorized_env {
            Some(env) => env,
            None => env.parse().map_err(anyhow::Error::from)?,
        };

        let result = match request {
            Request::Configure(request) => {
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
                    disposable: request.disposable,
                    data: false,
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
                    disposable: None,
                    data: request.data,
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
