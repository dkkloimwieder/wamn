//! Native operation adapters. Route admission always precedes execution.

use serde::Deserialize as _;
use serde_json::Value;
use wamn_app::native_routes::DeliveryError;
use wamn_env::env::worker::Task;
use wamn_identity_protocol::PrincipalId;
use wamn_registry::ProjectId;
use wamn_routes::host_wire::{
    EnvConfigureRequest, EnvOperationStatusRequest, ProjectEnvDeactivateRequest,
};
use wamn_routes::{HostAttachment, HostRouteAuthority};

use crate::control_route::{ProjectTarget, operation_refusal};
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
            Self::EnvStatus(request) => (&request.project, &request.env),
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
    ) -> Result<Value, Refusal> {
        use serde_json::from_value;
        use service::Request as Service;

        let authorized_target = match attachment.route.authority {
            HostRouteAuthority::ProjectAdmin => Some(
                ProjectTarget::deserialize(&payload)
                    .map_err(|_| Refusal::Delivery(DeliveryError::InvalidPayload))?,
            ),
            HostRouteAuthority::OrgAdmin => None,
            _ => unreachable!("execution requires org or project administration"),
        };
        authorize(authorized_target.as_ref().map(|target| &target.project)).await?;

        let operation = attachment.route.operation;
        let parsed = match operation {
            "env.configure" => from_value(payload).map(Request::Configure),
            "project_env.deactivate" => from_value(payload).map(Request::Deactivate),
            "env.operation_status" => from_value(payload).map(Request::EnvStatus),
            "api_service.create" => from_value(payload)
                .map(Service::CreateApiService)
                .map(Request::Service),
            "service_principal.create" => from_value(payload)
                .map(Service::CreatePrincipal)
                .map(Request::Service),
            "service_principal.disable" => from_value(payload)
                .map(Service::DisablePrincipal)
                .map(Request::Service),
            "pat.issue" => from_value(payload)
                .map(Service::IssuePat)
                .map(Request::Service),
            "pat.list" => from_value(payload)
                .map(Service::ListPats)
                .map(Request::Service),
            "pat.revoke" => from_value(payload)
                .map(Service::RevokePat)
                .map(Request::Service),
            _ => {
                return Err(
                    anyhow::anyhow!("unknown control execution operation {operation}").into(),
                );
            }
        };
        let request = parsed.map_err(anyhow::Error::from)?;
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
                    operation: operation.into(),
                    project,
                    env,
                    document: Some(request.document),
                    app,
                    disposable: request.disposable,
                    data: false,
                };
                self.operation_job(&task, command).await
            }
            Request::Deactivate(request) => {
                let task = Task::Env {
                    operation: operation.into(),
                    project,
                    env,
                    document: None,
                    app: None,
                    disposable: None,
                    data: request.data,
                };
                self.operation_job(&task, command).await
            }
            Request::EnvStatus(request) => self.env_status(&project, &env, &request.job).await,
            Request::Service(request) => {
                self.service(attachment.operation.as_str(), caller, project, env, request)
                    .await
            }
        };
        result.map_err(operation_refusal)
    }
}
