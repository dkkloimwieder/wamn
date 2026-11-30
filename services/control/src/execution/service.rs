//! Service administration selects one project database through its platform login.

use anyhow::Context as _;
use serde::Deserialize as _;
use serde_json::Value;
use sqlx::Connection as _;
use std::time::Duration;
use wamn_identity::api_service;
use wamn_identity::identity::app::service;
use wamn_identity_protocol::wire::PatResponse;
use wamn_identity_protocol::{PrincipalId, pat_prefix::PatPrefix};
use wamn_registry::{EnvName, ProjectId, Triple};
use wamn_role::RoleName;
use wamn_routes::host_operations as routes;
use wamn_routes::host_wire::{
    ApiServiceCreateRequest, ApiServiceCreateResult, PatIssueRequest, PatListRequest,
    PatListResult, PatRevokeRequest, ServicePrincipalCreateRequest, ServicePrincipalCreateResult,
    ServicePrincipalDisableResult, UserRoleRevokeResult,
};

use super::Execution;

pub(super) enum Request {
    CreateApiService(ApiServiceCreateRequest),
    CreatePrincipal(ServicePrincipalCreateRequest),
    DisablePrincipal(PatListRequest),
    IssuePat(PatIssueRequest),
    ListPats(PatListRequest),
    RevokePat(PatRevokeRequest),
}

impl Request {
    pub(super) fn target(&self) -> (&str, &str) {
        match self {
            Self::CreateApiService(request) => (&request.project, &request.env),
            Self::CreatePrincipal(request) => (&request.project, &request.env),
            Self::DisablePrincipal(request) | Self::ListPats(request) => {
                (&request.project, &request.env)
            }
            Self::IssuePat(request) => (&request.project, &request.env),
            Self::RevokePat(request) => (&request.project, &request.env),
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
            Request::CreateApiService(_) | Request::CreatePrincipal(_)
        ) {
            Some(service::platform_domain(&mut system).await?)
        } else {
            None
        };
        system.commit().await?;
        let login = self
            .handlers
            .logins
            .login(&triple, &instance)
            .await
            .context("read the project's administration login")?;
        let mut project = wamn_postgres::connect(login)
            .await
            .context("connect the project's administration login")?;
        let mut transaction = project.begin().await?;
        if !matches!(request, Request::ListPats(_)) {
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
            Request::CreateApiService(request) => {
                let roles: Vec<RoleName> = request
                    .roles
                    .into_iter()
                    .map(|role| RoleName::deserialize(Value::String(role)))
                    .collect::<Result<_, _>>()?;
                let domain = domain.as_ref().expect("service creation read the domain");
                let key = wamn_registry::project_env_key(
                    &self.handlers.org,
                    &triple.project,
                    &triple.env,
                );
                let token = api_service::create(
                    &mut transaction,
                    &key,
                    domain,
                    &api_service::Request {
                        org: &self.handlers.org,
                        project: &triple.project,
                        name: &request.name,
                        display_name: &request.display_name,
                        roles: &roles,
                        lifetime: Duration::from_secs(request.lifetime_seconds),
                    },
                )
                .await?;
                routes::API_SERVICE_CREATE.answer(token_result(token))?
            }
            Request::CreatePrincipal(request) => {
                let domain = domain.as_ref().expect("service creation read the domain");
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
                let principal: PrincipalId = request.principal_id.parse()?;
                service::disable(&mut transaction, &principal).await?;
                routes::SERVICE_PRINCIPAL_DISABLE.answer(ServicePrincipalDisableResult {
                    principal_id: principal.to_string(),
                    status: "disabled".into(),
                })?
            }
            Request::ListPats(request) => {
                let principal: PrincipalId = request.principal_id.parse()?;
                routes::PAT_LIST.answer(PatListResult {
                    pats: serde_json::to_value(service::list(&mut transaction, &principal).await?)?,
                })?
            }
            Request::IssuePat(request) => {
                let principal: PrincipalId = request.principal_id.parse()?;
                let token = service::issue(
                    &mut transaction,
                    &principal,
                    &request.label,
                    Duration::from_secs(request.lifetime_seconds),
                )
                .await?;
                routes::PAT_ISSUE.answer(token_result(token))?
            }
            Request::RevokePat(request) => {
                let prefix: PatPrefix = request.token_prefix.parse()?;
                service::revoke(&mut transaction, &prefix).await?;
                routes::PAT_REVOKE.answer(UserRoleRevokeResult { revoked: true })?
            }
        };
        transaction.commit().await?;
        Ok(result)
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
