//! The org and project routes of the control serving root
//! (docs/architecture/execution.md#host-run-routes).
//!
//! Every org route needs a current `org-admin` row of the caller in the
//! token's org. A project route needs that row or a current `project-admin`
//! row of the caller in the project that the request names. A write runs in
//! one transaction on the org's `control` login, inserts the caller and
//! the route's sealed operation id into its transaction identity, and tests
//! the role again inside it. Membership and administration writes use
//! `wamn_identity::identity::org`.
//!
//! A write that changes administrative authority or membership also changes the
//! application rows of each environment it covers, with the environment's
//! `wamn_platform` login, built at login from the registry, one transaction
//! per environment
//! (docs/architecture/overview.md#organization-membership-and-administration).
//! Every authority mutation commits system state first. Projection then locks
//! the org membership and reads current authority before each application write.
//! The system lock lasts until the application commits. The route reports
//! success only when every environment is done.
//!
//! The status routes mirror the combined project and env flags into
//! `platform.env` in each affected project database
//! (docs/architecture/execution.md#routing-and-availability): an inactivation
//! writes the environments first and commits the system rows last, and an
//! activation commits the system rows first.
//!
//! `project.create` writes a project of the org with no environment and no
//! copied administrator grants (docs/architecture/execution.md#host-run-routes).
//!
//! The read-only `env.status` route gets runtime status from Kubernetes. Optional
//! counts read the environment through its administration login and the
//! control store through its existing connection. Count failures answer null.
//!
use sqlx::Connection as _;
use sqlx::PgConnection as Client;
use wamn_registry::EnvStatus;
use wamn_routes::HostAttachment;
use wamn_routes::HostHandler;
use wamn_routes::HostRouteAuthority;
use wamn_routes::host_wire::{
    EnvRequest, MemberGrantRequest, MemberGrantResult, OrgAdminGrantRequest, OrgAdminGrantResult,
    ProjectAdminGrantRequest, ProjectAdminGrantResult, ProjectCreateRequest, ProjectCreated,
    ProjectRequest, ProjectStatus, UserActivateResult,
};
mod connection_test;
mod integration;
pub(crate) mod oauth_authorization;
mod oauth_authorization_store;
pub(crate) mod oauth_callback;
pub(crate) mod operations;
pub(crate) mod users;

use anyhow::Context as _;
use serde::Deserialize;
use serde_json::{Value, json};
use wamn_app::native_routes::{DeliveryError, PermissionDenial};
use wamn_authentication::administration::{AppTarget, require_platform_rows, write_env_status};
use wamn_authentication::identity_error::{IdentityError, IdentityRefusal};
use wamn_authentication::paging::{ListPage, Order};
use wamn_env::env_org::{create_project, org_project_envs, set_env_status, status_envs};
use wamn_env::status;
use wamn_identity::control_admission;
use wamn_identity::identity::app::project_authority;
use wamn_identity::identity::control::{
    control_projects_page, is_org_admin, is_project_admin, org_projects_page,
};
use wamn_identity::identity::org::{
    deactivate_org_membership, grant_member, grant_org_admin, grant_project_admin, org_users_page,
    project_envs, project_envs_page, project_members_page, reactivate_org_membership,
    revoke_member, revoke_org_admin, revoke_project_admin,
};
use wamn_identity_client::users::UserClient;
use wamn_identity_protocol::PrincipalId;
use wamn_postgres::ConnectionInput;

use crate::Writer;

/// Why an org route did not answer.
#[derive(Debug)]
pub(crate) enum Refusal {
    /// A delivery refusal, such as a caller without `org-admin`.
    Delivery(DeliveryError),
    /// A refusal that the route's contract declares: its code and its
    /// detail, answered as the error of the request element.
    Declared { code: &'static str, detail: Value },
    /// A failure of the host or of a service it calls.
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for Refusal {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

impl From<sqlx::Error> for Refusal {
    fn from(error: sqlx::Error) -> Self {
        Self::Failed(error.into())
    }
}

/// A refusal of the identity writes is the declared error of the route, with
/// the input member it names in `field`. Any other error is a failure.
impl From<wamn_identity_protocol::ParseIdentityError> for Refusal {
    fn from(source: wamn_identity_protocol::ParseIdentityError) -> Self {
        IdentityError::from(source).into()
    }
}

impl From<IdentityError> for Refusal {
    fn from(error: IdentityError) -> Self {
        let (code, field) = match error.refusal() {
            Some(IdentityRefusal::Invalid(field)) => ("invalid_input", field),
            Some(IdentityRefusal::ProjectNotFound) => ("project_not_found", "project"),
            Some(IdentityRefusal::ProjectExists) => ("project_exists", "project"),
            Some(IdentityRefusal::EnvNotFound) => ("env_not_found", "env"),
            Some(IdentityRefusal::UserNotActive) => ("user_not_active", "principal_id"),
            Some(IdentityRefusal::UserNotFound) => ("user_not_found", "principal_id"),
            Some(IdentityRefusal::UserInAnotherOrg) => ("user_in_another_org", "principal_id"),
            Some(IdentityRefusal::AdminCovered) => ("admin_covered", "principal_id"),
            None => return Self::Failed(error.into()),
        };
        Self::Declared {
            code,
            detail: json!({ "field": field }),
        }
    }
}

fn operation_refusal(error: anyhow::Error) -> Refusal {
    use wamn_identity::service::{ServiceError, ServiceErrorType};

    if let Some(service) = error.downcast_ref::<ServiceError>() {
        return match service.type_ {
            ServiceErrorType::InvalidInput(field) => Refusal::Declared {
                code: "invalid_input",
                detail: json!({"field":field}),
            },
            ServiceErrorType::NotFound(field) => Refusal::Declared {
                code: "not_found",
                detail: json!({"field":field}),
            },
            _ => Refusal::Failed(error),
        };
    }
    match error.downcast_ref::<wamn_kubernetes::job::ObservationError>() {
        Some(refusal) => Refusal::Declared {
            code: match refusal.type_ {
                wamn_kubernetes::job::ObservationErrorType::InvalidName => "invalid_input",
                wamn_kubernetes::job::ObservationErrorType::NotFound => "not_found",
            },
            detail: json!({"field":"job"}),
        },
        None => Refusal::Failed(error),
    }
}

/// What the org routes of one control host use.
pub(crate) struct ControlRoutes<'a> {
    /// The `control` login for reads.
    pub(crate) control: &'a sqlx::PgPool,
    /// A second `control` login that holds one write transaction at a time.
    pub(crate) writer: &'a Writer,
    /// The identity adapter for user management.
    pub(crate) identity: Option<&'a UserClient>,
    pub(crate) issuer: &'a str,
    /// The `wamn_platform` login of each project environment.
    pub(crate) logins: &'a crate::project_login::ProjectLogins,
    pub(crate) registry_token_metadata: bool,
    pub(crate) execution: Option<&'a crate::execution::Execution>,
    pub(crate) worker: Option<&'a wamn_kubernetes::job::Worker>,
    pub(crate) operation_jobs: Option<&'a wamn_kubernetes_client::kubernetes_api::KubernetesApi>,
    pub(crate) org: &'a wamn_registry::OrgId,
    pub(crate) oauth: Option<&'a oauth_authorization::Authorization>,
    pub(crate) connection_health: Option<&'a wamn_http::connection_health::ConnectionHealth>,
}

/// The project that a project route names, read before its own request.
#[derive(Deserialize)]
struct ProjectTarget {
    project: wamn_registry::ProjectId,
    env: Option<wamn_registry::EnvName>,
    source_env: Option<wamn_registry::EnvName>,
}

/// The request of `member.list`, beside its paging. The page refuses an
/// environment that is not text.
#[derive(Deserialize)]
struct MemberListTarget {
    project: wamn_registry::ProjectId,
    #[serde(default)]
    env: Value,
}

impl ControlRoutes<'_> {
    async fn execute(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &str,
        command: Option<&crate::platform_event::Command>,
    ) -> Result<Value, Refusal> {
        let input: Value = serde_json::from_str(payload).map_err(anyhow::Error::from)?;
        let mut writer = self.writer.lock().await?;
        let project = input["project"]
            .as_str()
            .map(str::parse::<wamn_registry::ProjectId>)
            .transpose()
            .map_err(anyhow::Error::from)?;
        // A first env apply can create projects. Its reservation checks each
        // selected project's flag before it changes the deployment.
        let project = if attachment.route.authority == HostRouteAuthority::ProjectAdmin {
            project.as_ref()
        } else {
            None
        };
        let transaction = self
            .begin_in(&mut writer, attachment, caller, project)
            .await?;
        transaction.commit().await?;
        drop(writer);
        self.execution
            .context("native control execution is absent")?
            .execute(
                &attachment.route.operation.parse().expect("host operation"),
                caller,
                payload,
                command,
            )
            .await
            .map_err(operation_refusal)
    }

    /// Serve one org or project route for `caller`.
    pub(crate) async fn handle(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &str,
    ) -> Result<Value, Refusal> {
        use crate::platform_event::{self, Outcome};

        let command = platform_event::command(attachment.route.operation, *caller, payload);
        if let Some(command) = &command {
            let active = self
                .read(caller, async |connection| {
                    Ok(crate::control_sql::login_matches_org(connection, self.org).await?)
                })
                .await?;
            if !active {
                return Err(denied(attachment));
            }
            let mut writer = self.writer.lock().await?;
            platform_event::record(&mut writer, self.org, command, Outcome::Started, None).await?;
        }
        let result = self
            .handle_command(attachment, caller, payload, command.as_ref())
            .await;
        if let (Some(command), Err(error)) = (&command, &result) {
            let outcome = match error {
                Refusal::Failed(_) => {
                    Outcome::Failed("Control could not dispatch the lifecycle command.")
                }
                Refusal::Declared { .. } | Refusal::Delivery(_) => Outcome::Refused,
            };
            let recorded = async {
                let mut writer = self.writer.lock().await?;
                platform_event::record(&mut writer, self.org, command, outcome, None).await
            }
            .await;
            if let Err(error) = recorded {
                tracing::error!(%error, command_id = %command.id, "record the control command outcome");
            }
        }
        result
    }

    async fn handle_command(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &str,
        command: Option<&crate::platform_event::Command>,
    ) -> Result<Value, Refusal> {
        let admitted = match attachment.route.authority {
            HostRouteAuthority::OrgAdmin => {
                self.read(caller, async |connection| {
                    self.admits(connection, caller, None).await
                })
                .await?
            }
            HostRouteAuthority::ProjectAdmin => {
                let project = parse::<ProjectTarget>(payload)?.project;
                self.read(caller, async |connection| {
                    self.admits(connection, caller, Some(&project)).await
                })
                .await?
            }
            // A read for every control caller: `org-admin`, or `project-admin`
            // of a project of the org.
            HostRouteAuthority::Member => {
                let org_admin = self
                    .read(caller, async |connection| {
                        self.admits(connection, caller, None).await
                    })
                    .await?;
                control_admission::admits_member(
                    org_admin,
                    self.read(caller, async |connection| {
                        Ok(
                            !control_projects_page(connection, caller, self.org, None, Some(1))
                                .await?
                                .is_empty(),
                        )
                    }),
                )
                .await?
            }
            authority @ (HostRouteAuthority::Admin | HostRouteAuthority::Granted) => {
                return Err(Refusal::Failed(anyhow::anyhow!(
                    "the control host does not admit the authority {authority:?}"
                )));
            }
        };
        if !admitted {
            return Err(denied(attachment));
        }
        match attachment.route.handler {
            HostHandler::ControlExecution => {
                self.execute(attachment, caller, payload, command).await
            }
            HostHandler::OperationJob => {
                self.operation_job(attachment, caller, payload, command)
                    .await
            }
            HostHandler::IntegrationAdministration => {
                self.integration_administration(attachment, caller, payload)
                    .await
            }
            HostHandler::UserList => {
                let page = control_page(
                    payload,
                    attachment,
                    caller,
                    self.org,
                    None,
                    Order::Principal,
                )?;
                let users = self
                    .read(caller, async |connection| {
                        Ok(org_users_page(
                            connection,
                            self.org,
                            page.after(0),
                            page.after_principal(),
                            page.read_limit(),
                        )
                        .await?)
                    })
                    .await?;
                Ok(page.answer("users", users, |row| json!([row.email, row.principal_id])))
            }
            HostHandler::ProjectList => {
                let page =
                    control_page(payload, attachment, caller, self.org, None, Order::Project)?;
                let projects = self
                    .read(caller, async |connection| {
                        Ok(org_projects_page(
                            connection,
                            self.org,
                            page.after(0),
                            page.read_limit(),
                        )
                        .await?)
                    })
                    .await?;
                Ok(page.answer("projects", projects, |row| json!([row.name])))
            }
            HostHandler::UserCreate => self.create_user(attachment, caller, payload).await,
            HostHandler::UserInvite => self.invite(attachment, caller, payload).await,
            HostHandler::UserDisable => self.disable_user(payload).await,
            HostHandler::UserActivate => {
                let principal = principal(payload)?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self.begin(&mut writer, attachment, caller).await?;
                reactivate_org_membership(&mut transaction, &principal, self.org).await?;
                transaction.commit().await?;
                Ok(serde_json::to_value(UserActivateResult {
                    principal_id: principal.to_string(),
                    status: "active".into(),
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::UserDeactivate => {
                let principal = principal(payload)?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self.begin(&mut writer, attachment, caller).await?;
                deactivate_org_membership(&mut transaction, &principal, self.org).await?;
                transaction.commit().await?;
                let project_envs = self.project_envs(caller, None).await?;
                self.write_apps(&mut writer, attachment, caller, &principal, &project_envs)
                    .await?;
                Ok(serde_json::to_value(UserActivateResult {
                    principal_id: principal.to_string(),
                    status: "inactive".into(),
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::OrgAdminGrant => {
                let principal = principal(payload)?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self.begin(&mut writer, attachment, caller).await?;
                grant_org_admin(&mut transaction, &principal, self.org).await?;
                transaction.commit().await?;
                let project_envs = self.project_envs(caller, None).await?;
                self.write_apps(&mut writer, attachment, caller, &principal, &project_envs)
                    .await?;
                Ok(serde_json::to_value(OrgAdminGrantResult {
                    principal_id: principal.to_string(),
                    org_admin: true,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::OrgAdminRevoke => {
                let principal = principal(payload)?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self.begin(&mut writer, attachment, caller).await?;
                revoke_org_admin(&mut transaction, &principal, self.org).await?;
                transaction.commit().await?;
                let project_envs = self.project_envs(caller, None).await?;
                self.write_apps(&mut writer, attachment, caller, &principal, &project_envs)
                    .await?;
                Ok(serde_json::to_value(OrgAdminGrantResult {
                    principal_id: principal.to_string(),
                    org_admin: false,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::EnvList => {
                let request: ProjectTarget = parse(payload)?;
                let page = control_page(
                    payload,
                    attachment,
                    caller,
                    self.org,
                    Some(&request.project),
                    Order::Env,
                )?;
                let envs = self
                    .read(caller, async |connection| {
                        Ok(project_envs_page(
                            connection,
                            self.org,
                            &request.project,
                            page.after(0),
                            page.read_limit(),
                        )
                        .await?)
                    })
                    .await?;
                Ok(page.answer("envs", envs, |row| json!([row.name])))
            }
            HostHandler::EnvStatus => {
                let request: EnvRequest = parse(payload)?;
                if !self
                    .read(caller, async |connection| {
                        Ok(project_envs(connection, self.org, &request.project).await?)
                    })
                    .await?
                    .iter()
                    .any(|entry| entry.name == request.env)
                {
                    return Err(Refusal::Declared {
                        code: "env_not_found",
                        detail: json!({ "field": "env" }),
                    });
                }
                let namespace = self.logins.namespace(&request.env).await?;
                let status =
                    crate::env_status::read(&namespace, self.org, &request.project, &request.env)
                        .await?;
                let login = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    self.login(&request.project, &request.env),
                )
                .await;
                let app = async {
                    let login = login?.map_err(|_| {
                        anyhow::anyhow!("no administration login for status counts")
                    })?;
                    app_counts(login, caller).await
                };
                let memberships = async {
                    let mut transaction =
                        wamn_identity::identity::transaction::read_pool(self.control, caller)
                            .await?;
                    let count = crate::control_sql::membership_count(
                        &mut transaction,
                        self.org,
                        &request.project,
                        &request.env,
                    )
                    .await?;
                    transaction.commit().await?;
                    anyhow::Ok(count)
                };
                let result = Box::pin(status::status_with_counts(
                    status,
                    &request.project,
                    &request.env,
                    app,
                    memberships,
                ))
                .await;
                Ok(serde_json::to_value(result).map_err(anyhow::Error::from)?)
            }
            HostHandler::MemberList => {
                let request: MemberListTarget = parse(payload)?;
                let page = control_page(
                    payload,
                    attachment,
                    caller,
                    self.org,
                    Some(&request.project),
                    Order::Principal,
                )?;
                let env = request
                    .env
                    .as_str()
                    .map(str::parse::<wamn_registry::EnvName>)
                    .transpose()
                    .map_err(|_| Refusal::Declared {
                        code: "invalid_input",
                        detail: json!({"field":"env"}),
                    })?;
                let members = self
                    .read(caller, async |connection| {
                        Ok(project_members_page(
                            connection,
                            self.org,
                            &request.project,
                            env.as_ref(),
                            page.after(0),
                            page.after_principal(),
                            page.read_limit(),
                        )
                        .await?)
                    })
                    .await?;
                Ok(page.answer("members", members, |row| {
                    json!([row.email, row.principal_id])
                }))
            }
            HostHandler::MemberGrant => {
                let request: MemberGrantRequest = parse(payload)?;
                let principal = parse_principal(&request.principal_id)?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self
                    .begin_in(&mut writer, attachment, caller, Some(&request.project))
                    .await?;
                grant_member(
                    &mut transaction,
                    &principal,
                    self.org,
                    &request.project,
                    &request.env,
                )
                .await?;
                transaction.commit().await?;
                let project_envs = [(request.project.clone(), request.env.clone())];
                self.write_apps(&mut writer, attachment, caller, &principal, &project_envs)
                    .await?;
                Ok(serde_json::to_value(MemberGrantResult {
                    principal_id: principal.to_string(),
                    project: request.project.to_string(),
                    env: request.env.to_string(),
                    member: true,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::MemberRevoke => {
                let request: MemberGrantRequest = parse(payload)?;
                let principal = parse_principal(&request.principal_id)?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self
                    .begin_in(&mut writer, attachment, caller, Some(&request.project))
                    .await?;
                revoke_member(
                    &mut transaction,
                    &principal,
                    self.org,
                    &request.project,
                    &request.env,
                )
                .await?;
                transaction.commit().await?;
                let project_envs = [(request.project.clone(), request.env.clone())];
                self.write_apps(&mut writer, attachment, caller, &principal, &project_envs)
                    .await?;
                Ok(serde_json::to_value(MemberGrantResult {
                    principal_id: principal.to_string(),
                    project: request.project.to_string(),
                    env: request.env.to_string(),
                    member: false,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::ProjectAdminGrant => {
                let request: ProjectAdminGrantRequest = parse(payload)?;
                let principal = parse_principal(&request.principal_id)?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self
                    .begin_in(&mut writer, attachment, caller, Some(&request.project))
                    .await?;
                grant_project_admin(&mut transaction, &principal, self.org, &request.project)
                    .await?;
                transaction.commit().await?;
                let project_envs = self.project_envs(caller, Some(&request.project)).await?;
                self.write_apps(&mut writer, attachment, caller, &principal, &project_envs)
                    .await?;
                Ok(serde_json::to_value(ProjectAdminGrantResult {
                    principal_id: principal.to_string(),
                    project: request.project.to_string(),
                    project_admin: true,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::ProjectAdminRevoke => {
                let request: ProjectAdminGrantRequest = parse(payload)?;
                let principal = parse_principal(&request.principal_id)?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self
                    .begin_in(&mut writer, attachment, caller, Some(&request.project))
                    .await?;
                revoke_project_admin(&mut transaction, &principal, self.org, &request.project)
                    .await?;
                transaction.commit().await?;
                let project_envs = self.project_envs(caller, Some(&request.project)).await?;
                self.write_apps(&mut writer, attachment, caller, &principal, &project_envs)
                    .await?;
                Ok(serde_json::to_value(ProjectAdminGrantResult {
                    principal_id: principal.to_string(),
                    project: request.project.to_string(),
                    project_admin: false,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::EnvActivate | HostHandler::EnvDeactivate => {
                let request: EnvRequest = parse(payload)?;
                let status = if attachment.route.handler == HostHandler::EnvActivate {
                    EnvStatus::Active
                } else {
                    EnvStatus::Inactive
                };
                self.set_status(
                    attachment,
                    caller,
                    &request.project,
                    Some(&request.env),
                    status,
                )
                .await?;
                Ok(serde_json::to_value(wamn_routes::host_wire::EnvStatus {
                    project: request.project,
                    env: request.env,
                    status: status.as_str(),
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::ProjectActivate | HostHandler::ProjectDeactivate => {
                let request: ProjectRequest = parse(payload)?;
                let status = if attachment.route.handler == HostHandler::ProjectActivate {
                    EnvStatus::Active
                } else {
                    EnvStatus::Inactive
                };
                self.set_status(attachment, caller, &request.project, None, status)
                    .await?;
                Ok(serde_json::to_value(ProjectStatus {
                    project: request.project,
                    status: status.as_str(),
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::ProjectCreate => {
                let request: ProjectCreateRequest = parse(payload)?;
                let project = request.project.parse().map_err(|_| Refusal::Declared {
                    code: "invalid_input",
                    detail: json!({ "field": "project" }),
                })?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self.begin(&mut writer, attachment, caller).await?;
                create_project(&mut transaction, self.org, &project).await?;
                crate::control_sql::check_project_roles(&mut transaction, self.org, &project)
                    .await?;
                transaction.commit().await?;
                Ok(
                    serde_json::to_value(ProjectCreated { project })
                        .map_err(anyhow::Error::from)?,
                )
            }
            handler => Err(Refusal::Failed(anyhow::anyhow!(
                "the control host does not serve the host handler {handler:?}"
            ))),
        }
    }

    /// Change one registry flag and mirror effective admission into the affected databases.
    async fn set_status(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        project: &wamn_registry::ProjectId,
        env: Option<&wamn_registry::EnvName>,
        status: EnvStatus,
    ) -> Result<(), Refusal> {
        let mut writer = self.writer.lock().await?;
        let mut transaction = self.begin(&mut writer, attachment, caller).await?;
        let project_scope = env.is_none().then_some(project);
        if let Some(env) = env {
            status_envs(&mut transaction, self.org, project, env).await?;
        }
        let mut before =
            crate::control_sql::status_mirrors(&mut transaction, self.org, project_scope, env)
                .await?;
        transaction.commit().await?;
        let logins = async {
            let mut logins = Vec::with_capacity(before.len());
            for mirror in &before {
                let triple = wamn_registry::Triple::new(
                    self.org.clone(),
                    mirror.env.clone(),
                    mirror.project.clone(),
                );
                let login =
                    self.logins
                        .login(&triple, &mirror.instance)
                        .await
                        .map_err(|error| {
                            tracing::warn!(%error, %triple, "no administration login");
                            incomplete(&mirror.project, &mirror.env, &[])
                        })?;
                logins.push(ConnectionInput::from(login));
            }

            Ok::<_, Refusal>(logins)
        }
        .await;

        // Finish any pending revocations before a retry can make the project active again.
        if env.is_none() && status == EnvStatus::Active {
            self.refresh_nats_revocations(&before).await?;
        }
        let activation_logins = if status == EnvStatus::Inactive {
            for mirror in &mut before {
                mirror.status = EnvStatus::Inactive;
            }
            self.write_statuses(attachment, caller, &before, logins?)
                .await?;
            None
        } else {
            Some(logins)
        };

        let mut transaction = self.begin(&mut writer, attachment, caller).await?;
        if let Some(env) = env {
            let envs = status_envs(&mut transaction, self.org, project, env).await?;
            set_env_status(&mut transaction, self.org, project, &envs, status).await?;
        } else {
            let updated =
                crate::control_sql::set_project_status(&mut transaction, self.org, project, status)
                    .await?;
            if !updated {
                return Err(Refusal::Declared {
                    code: "project_not_found",
                    detail: json!({"field":"project"}),
                });
            }
        }
        let mirrors =
            crate::control_sql::status_mirrors(&mut transaction, self.org, project_scope, env)
                .await?;
        let stable = before.len() == mirrors.len()
            && before.iter().zip(&mirrors).all(|(old, new)| {
                old.project == new.project && old.env == new.env && old.instance == new.instance
            });
        if !stable {
            return Err(anyhow::anyhow!("project deployment changed during status update").into());
        }
        transaction.commit().await?;
        if let Some(logins) = activation_logins {
            self.write_statuses(attachment, caller, &mirrors, logins?)
                .await?;
        } else if env.is_none() {
            self.refresh_nats_revocations(&mirrors).await?;
        }
        Ok(())
    }

    async fn refresh_nats_revocations(
        &self,
        mirrors: &[crate::control_sql::StatusMirror],
    ) -> Result<(), Refusal> {
        if let Some(identity) = self.identity {
            for mirror in mirrors {
                identity
                    .refresh_nats(&wamn_identity_protocol::nats::RefreshAccount {
                        env: mirror.env.clone(),
                    })
                    .await?;
            }
        }
        Ok(())
    }

    /// Write each mirror in its own transaction and report any partial completion.
    async fn write_statuses(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        mirrors: &[crate::control_sql::StatusMirror],
        logins: Vec<ConnectionInput<'static>>,
    ) -> Result<(), Refusal> {
        let mut completed: Vec<String> = Vec::new();
        for (mirror, login) in mirrors.iter().zip(logins) {
            let crate::control_sql::StatusMirror {
                project,
                env,
                status,
                ..
            } = mirror;
            match write_status(login, attachment, caller, *status).await {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(
                        error = format!("{error:#}"),
                        %project,
                        %env,
                        reference = attachment.reference,
                        "a project database status write failed"
                    );
                    return Err(incomplete(project, env, &completed));
                }
            }
            completed.push(format!("{project}/{env}"));
        }
        Ok(())
    }

    async fn login(
        &self,
        project: &wamn_registry::ProjectId,
        env: &wamn_registry::EnvName,
    ) -> Result<ConnectionInput<'static>, Refusal> {
        self.logins
            .options(project, env)
            .await
            .map(ConnectionInput::from)
            .map_err(|error| {
                tracing::warn!(error = format!("{error:#}"), %project, %env, "no administration login");
                incomplete(project, env, &[])
            })
    }

    /// Read each environment's administration login before the first write.
    async fn logins(
        &self,
        project_envs: &[(wamn_registry::ProjectId, wamn_registry::EnvName)],
    ) -> Result<Vec<ConnectionInput<'static>>, Refusal> {
        let mut logins = Vec::with_capacity(project_envs.len());
        for (project, env) in project_envs {
            logins.push(self.login(project, env).await?);
        }
        Ok(logins)
    }

    async fn read_transaction(
        &self,
        caller: &PrincipalId,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, Refusal> {
        Ok(wamn_identity::identity::transaction::read_pool(self.control, caller).await?)
    }

    async fn read<T>(
        &self,
        caller: &PrincipalId,
        work: impl AsyncFnOnce(&mut Client) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let mut transaction = self.read_transaction(caller).await?;
        let value = work(&mut transaction).await?;
        transaction.commit().await?;
        Ok(value)
    }

    /// Every current environment of the selected target.
    async fn project_envs(
        &self,
        caller: &PrincipalId,
        project: Option<&wamn_registry::ProjectId>,
    ) -> Result<Vec<(wamn_registry::ProjectId, wamn_registry::EnvName)>, Refusal> {
        self.read(caller, async |connection| {
            Ok(org_project_envs(connection, self.org, project).await?)
        })
        .await
    }

    /// Project current authority while holding the user's system membership lock.
    async fn write_apps(
        &self,
        writer: &mut Client,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        principal: &PrincipalId,
        project_envs: &[(wamn_registry::ProjectId, wamn_registry::EnvName)],
    ) -> Result<(), Refusal> {
        let logins = self.logins(project_envs).await?;
        let mut system = writer.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut system,
            caller,
            "",
            "",
            Some(attachment.operation.as_str()),
            None,
        )
        .await?;
        wamn_identity::identity::org::lock_membership(&mut system, principal, self.org).await?;
        let mut completed = Vec::new();
        for ((project, env), login) in project_envs.iter().zip(logins) {
            let target = AppTarget {
                org: self.org,
                project,
                env,
            };
            match write_app(
                &mut system,
                login,
                target,
                attachment,
                caller,
                principal,
                self.issuer,
            )
            .await
            {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(
                        error = format!("{error:#}"),
                        %project,
                        %env,
                        "an application projection failed"
                    );
                    return Err(incomplete(project, env, &completed));
                }
            }
            completed.push(format!("{project}/{env}"));
        }
        system.commit().await?;
        Ok(())
    }

    /// Open the write transaction of one org route.
    async fn begin<'c>(
        &self,
        writer: &'c mut Client,
        attachment: &HostAttachment,
        caller: &PrincipalId,
    ) -> Result<sqlx::Transaction<'c, sqlx::Postgres>, Refusal> {
        self.begin_in(writer, attachment, caller, None).await
    }

    /// Open the write transaction of one route: bind the caller and the
    /// sealed operation id, and test the route's role again inside it.
    async fn begin_in<'c>(
        &self,
        writer: &'c mut Client,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        project: Option<&wamn_registry::ProjectId>,
    ) -> Result<sqlx::Transaction<'c, sqlx::Postgres>, Refusal> {
        let mut transaction = writer.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut transaction,
            caller,
            "",
            "",
            Some(attachment.operation.as_str()),
            None,
        )
        .await?;
        if !self.admits(&mut transaction, caller, project).await? {
            return Err(denied(attachment));
        }
        Ok(transaction)
    }

    /// Whether `caller` holds `org-admin` in the org, or `project-admin` in
    /// `project` when a project route names one.
    async fn admits(
        &self,
        client: &mut sqlx::PgConnection,
        caller: &PrincipalId,
        project: Option<&wamn_registry::ProjectId>,
    ) -> Result<bool, Refusal> {
        match project {
            Some(project) => Ok(is_project_admin(client, caller, self.org, project).await?),
            None => Ok(is_org_admin(client, caller, self.org).await?),
        }
    }
}

async fn app_counts(
    login: ConnectionInput<'_>,
    caller: &PrincipalId,
) -> anyhow::Result<(i32, i32)> {
    let mut client = wamn_postgres::connect(login).await?;
    let mut transaction =
        wamn_identity::identity::transaction::read_connection(&mut client, caller).await?;
    let counts = crate::control_sql::app_counts(&mut transaction).await?;
    transaction.commit().await?;
    Ok(counts)
}

/// One environment's application write, in its own transaction on its
/// administration login.
async fn write_app(
    system: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    login: ConnectionInput<'_>,
    target: AppTarget<'_>,
    attachment: &HostAttachment,
    caller: &PrincipalId,
    principal: &PrincipalId,
    issuer: &str,
) -> anyhow::Result<()> {
    let mut client = wamn_postgres::connect(login).await?;

    let result = async {
        let mut transaction = client.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut transaction,
            caller,
            "",
            "",
            Some(attachment.operation.as_str()),
            None,
        )
        .await?;
        require_platform_rows(&mut transaction).await?;
        project_authority(system, &mut transaction, target, principal, issuer).await?;
        transaction.commit().await?;
        anyhow::Ok(())
    }
    .await;
    drop(client);
    result
}

/// One project database's admission mirror, in its own transaction on its
/// administration login.
async fn write_status(
    login: ConnectionInput<'_>,
    attachment: &HostAttachment,
    caller: &PrincipalId,
    status: EnvStatus,
) -> anyhow::Result<()> {
    let mut client = wamn_postgres::connect(login)
        .await
        .context("connect the administration login")?;

    let result = async {
        let mut transaction = client.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut transaction,
            caller,
            "",
            "",
            Some(attachment.operation.as_str()),
            None,
        )
        .await?;
        require_platform_rows(&mut transaction).await?;
        write_env_status(&mut transaction, status).await?;
        transaction.commit().await?;
        anyhow::Ok(())
    }
    .await;
    drop(client);
    result
}

/// Bind a list cursor to this operation and the current authorization target.
pub(crate) fn control_page(
    payload: &str,
    attachment: &HostAttachment,
    caller: &PrincipalId,
    org: &wamn_registry::OrgId,
    project: Option<&wamn_registry::ProjectId>,
    order: Order,
) -> Result<ListPage, Refusal> {
    let input: Value = parse(payload)?;
    let Some(fields) = input.as_object() else {
        return Err(Refusal::Delivery(DeliveryError::InvalidPayload));
    };
    // Only `member.list` filters by environment, and only its cursor binds it.
    let filtered = attachment.route.handler == HostHandler::MemberList;
    if fields.keys().any(|key| {
        !(matches!(key.as_str(), "limit" | "cursor")
            || key == "project" && project.is_some()
            || key == "env" && filtered)
    }) {
        return Err(Refusal::Delivery(DeliveryError::InvalidPayload));
    }
    let mut target =
        json!({"principal": caller.to_string().as_str(), "org": org, "project": project});
    if filtered {
        let env = match fields.get("env") {
            None => Value::Null,
            Some(Value::String(env)) => json!(env),
            Some(_) => {
                return Err(Refusal::Declared {
                    code: "invalid_input",
                    detail: json!({ "field": "env" }),
                });
            }
        };
        target["env"] = env;
    }
    Ok(ListPage::new(
        &input,
        attachment.operation.as_str(),
        target,
        order,
    )?)
}

/// The request of a route, or the delivery refusal of a payload that is not
/// one.
pub(crate) fn parse<T: serde::de::DeserializeOwned>(payload: &str) -> Result<T, Refusal> {
    serde_json::from_str(payload).map_err(|_| Refusal::Delivery(DeliveryError::InvalidPayload))
}

/// The principal a write route names.
fn principal(payload: &str) -> Result<PrincipalId, Refusal> {
    let request: OrgAdminGrantRequest = parse(payload)?;
    parse_principal(&request.principal_id)
}

fn parse_principal(principal_id: &str) -> Result<PrincipalId, Refusal> {
    principal_id
        .parse()
        .map_err(|_| Refusal::Delivery(DeliveryError::InvalidPayload))
}

/// The refusal of a write whose application rows stopped at `project/env`,
/// with the environments that completed.
fn incomplete(
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
    completed: &[String],
) -> Refusal {
    Refusal::Declared {
        code: "app_write_incomplete",
        detail: json!({
            "env": format!("{project}/{env}"),
            "completed": completed,
        }),
    }
}

fn denied(attachment: &HostAttachment) -> Refusal {
    Refusal::Delivery(DeliveryError::PermissionDenied(PermissionDenial {
        operation: attachment.operation.to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_paging_binds_routes_and_reports_declared_fields() {
        let principal: PrincipalId = "00000000-0000-0000-0000-000000000001".parse().unwrap();
        for (handler, order, project, wrapper) in [
            (HostHandler::ProjectList, Order::Project, None, "projects"),
            (HostHandler::UserList, Order::Principal, None, "users"),
            (HostHandler::EnvList, Order::Env, Some("widgets"), "envs"),
            (
                HostHandler::MemberList,
                Order::Principal,
                Some("widgets"),
                "members",
            ),
            (HostHandler::ControlMine, Order::Project, None, "projects"),
        ] {
            let project = project
                .map(str::parse::<wamn_registry::ProjectId>)
                .transpose()
                .unwrap();
            let project = project.as_ref();
            let attachment = wamn_routes::HostRouteSet::Control
                .attachments()
                .find(|(_, attachment)| attachment.route.handler == handler)
                .unwrap()
                .1;
            let page = control_page(
                "{\"limit\":1}",
                attachment,
                &principal,
                &"acme".parse().unwrap(),
                project,
                order,
            )
            .unwrap();
            let key = if order == Order::Principal {
                json!(["a@example.invalid", principal.to_string().as_str()])
            } else {
                json!(["a"])
            };
            let first = page.answer(wrapper, vec![key.clone(), key], Clone::clone);
            assert!(first["total"].is_null());
            let request = json!({"cursor":first["next_cursor"]}).to_string();
            assert!(
                control_page(
                    &request,
                    attachment,
                    &principal,
                    &"other".parse().unwrap(),
                    project,
                    order
                )
                .is_err()
            );
            if project.is_some() {
                assert!(
                    control_page(
                        &request,
                        attachment,
                        &principal,
                        &"acme".parse().unwrap(),
                        Some(&"other".parse().unwrap()),
                        order
                    )
                    .is_err()
                );
            }
            let last = control_page(
                &request,
                attachment,
                &principal,
                &"acme".parse().unwrap(),
                project,
                order,
            )
            .unwrap()
            .answer(wrapper, Vec::<Value>::new(), Clone::clone);
            assert!(last["next_cursor"].is_null());
            assert!(last["total"].is_null());
            for (input, field) in [
                ("{\"limit\":0}", "limit"),
                ("{\"cursor\":\"bad\"}", "cursor"),
            ] {
                assert!(
                    matches!(control_page(input, attachment, &principal, &"acme".parse().unwrap(), project, order),
                    Err(Refusal::Declared {code: "invalid_input", detail}) if ({ let observed = &(detail); observed["field"] == serde_json::json!(field) }))
                );
            }
            assert_eq!(
                control_page(
                    "{}",
                    attachment,
                    &principal,
                    &"acme".parse().unwrap(),
                    project,
                    order
                )
                .unwrap()
                .read_limit(),
                None
            );
        }
    }

    #[test]
    fn member_list_cursor_binds_the_env() {
        let principal: PrincipalId = "00000000-0000-0000-0000-000000000001".parse().unwrap();
        let attachment = |handler| {
            wamn_routes::HostRouteSet::Control
                .attachments()
                .find(|(_, attachment)| attachment.route.handler == handler)
                .unwrap()
                .1
        };
        let members = attachment(HostHandler::MemberList);
        let page = |payload: &str| {
            control_page(
                payload,
                members,
                &principal,
                &"acme".parse().unwrap(),
                Some(&"widgets".parse().unwrap()),
                Order::Principal,
            )
        };
        let key = json!(["a@example.invalid", principal.to_string().as_str()]);
        let cursor = page("{\"limit\":1,\"env\":\"dev\"}").unwrap().answer(
            "members",
            vec![key.clone(), key],
            Clone::clone,
        )["next_cursor"]
            .clone();
        assert!(page(&json!({"cursor": cursor, "env": "dev"}).to_string()).is_ok());
        for request in [
            json!({"cursor": cursor, "env": "prod"}),
            json!({"cursor": cursor}),
        ] {
            assert!(matches!(
                page(&request.to_string()),
                Err(Refusal::Declared {code: "invalid_input", detail}) if ({ let observed = &(detail); observed["field"] == serde_json::json!("cursor") })
            ));
        }
        for input in ["{\"env\":null}", "{\"env\":1}"] {
            assert!(matches!(
                page(input),
                Err(Refusal::Declared {code: "invalid_input", detail}) if ({ let observed = &(detail); observed["field"] == serde_json::json!("env") })
            ));
        }
        assert!(matches!(
            control_page(
                "{\"env\":\"dev\"}",
                attachment(HostHandler::EnvList),
                &principal,
                &"acme".parse().unwrap(),
                Some(&"widgets".parse().unwrap()),
                Order::Env,
            ),
            Err(Refusal::Delivery(DeliveryError::InvalidPayload))
        ));
    }
}
