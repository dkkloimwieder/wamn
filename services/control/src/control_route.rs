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
use wamn_registry::{EnvName, EnvStatus, ProjectId};
use wamn_routes::HostAttachment;
use wamn_routes::HostHandler;
use wamn_routes::HostRouteAuthority;
use wamn_routes::host_wire::{
    DeclaredRefusal, EnvListResult, EnvListResultEnv, EnvListResultEnvState, EnvRequest,
    MemberGrantRequest, MemberGrantResult, MemberListResult, MemberListResultMember,
    OrgAdminGrantRequest, OrgAdminGrantResult, ProjectAdminGrantRequest, ProjectAdminGrantResult,
    ProjectCreateRequest, ProjectCreated, ProjectListResult, ProjectRequest, ProjectStatus,
    UserActivateResult, UserListResult, UserListResultUser,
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
use wamn_app::native_routes::{DeliveryError, PermissionDenial, Refusal, parse};
use wamn_authentication::administration::{AppTarget, require_platform_rows, write_env_status};
use wamn_authentication::identity_error::{IdentityError, IdentityRefusal};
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

use crate::paging::{ListPage, Order};
use crate::writer::Writer;

/// A refusal of the identity writes is the declared error of the route, with
/// the input member it names in `field`. Any other error is a failure.
pub(super) fn identity_refusal(error: IdentityError) -> Refusal {
    Refusal::from(match error.refusal() {
        Some(IdentityRefusal::Invalid(field)) => DeclaredRefusal::InvalidInput {
            field: json!(field),
        },
        Some(IdentityRefusal::ProjectNotFound) => DeclaredRefusal::ProjectNotFound {
            field: json!("project"),
        },
        Some(IdentityRefusal::ProjectExists) => DeclaredRefusal::ProjectExists {
            field: json!("project"),
        },
        Some(IdentityRefusal::EnvNotFound) => DeclaredRefusal::EnvNotFound {
            field: json!("env"),
        },
        Some(IdentityRefusal::UserNotActive) => DeclaredRefusal::UserNotActive {
            field: json!("principal_id"),
        },
        Some(IdentityRefusal::UserNotFound) => DeclaredRefusal::UserNotFound {
            field: json!("principal_id"),
        },
        Some(IdentityRefusal::UserInAnotherOrg) => DeclaredRefusal::UserInAnotherOrg {
            field: json!("principal_id"),
        },
        Some(IdentityRefusal::AdminCovered) => DeclaredRefusal::AdminCovered {
            field: json!("principal_id"),
        },
        None => return Refusal::Failed(error.into()),
    })
}

pub(crate) fn operation_refusal(error: anyhow::Error) -> Refusal {
    use wamn_identity::service::{ServiceError, ServiceErrorType};

    if let Some(service) = error.downcast_ref::<ServiceError>() {
        return match service.type_ {
            ServiceErrorType::InvalidInput(field) => Refusal::from(DeclaredRefusal::InvalidInput {
                field: json!(field),
            }),
            ServiceErrorType::NotFound(field) => Refusal::from(DeclaredRefusal::NotFound {
                field: json!(field),
            }),
            _ => Refusal::Failed(error),
        };
    }
    match error.downcast_ref::<wamn_kubernetes::job::ObservationError>() {
        Some(refusal) => Refusal::from(match refusal.type_ {
            wamn_kubernetes::job::ObservationErrorType::InvalidName => {
                DeclaredRefusal::InvalidInput {
                    field: json!("job"),
                }
            }
            wamn_kubernetes::job::ObservationErrorType::NotFound => DeclaredRefusal::NotFound {
                field: json!("job"),
            },
        }),
        None => Refusal::Failed(error),
    }
}

enum Projection<'a> {
    None,
    Org,
    Project(&'a ProjectId),
    Env(&'a ProjectId, &'a EnvName),
}

/// What the org routes of one control host use.
pub(crate) struct ControlRoutes<'a> {
    /// The `control` login for reads.
    pub(crate) control: &'a sqlx::PgPool,
    /// A second `control` login that holds one write transaction at a time.
    pub(crate) writer: &'a Writer,
    /// The identity adapter for user management.
    pub(crate) identity: &'a UserClient,
    pub(crate) issuer: &'a str,
    /// The `wamn_platform` login of each project environment.
    pub(crate) logins: &'a crate::project_login::ProjectLogins,
    pub(crate) execution: crate::execution::Execution<'a>,
    pub(crate) org: &'a wamn_registry::OrgId,
    pub(crate) oauth: Option<&'a oauth_authorization::Authorization>,
    pub(crate) connection_health: &'a crate::connection_health::ConnectionHealth,
}

/// The project that a project route names, read before its own request.
#[derive(Deserialize)]
pub(crate) struct ProjectTarget {
    pub(crate) project: ProjectId,
    pub(crate) env: Option<EnvName>,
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
    async fn authorize_execution(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        project: Option<&ProjectId>,
    ) -> Result<(), Refusal> {
        if !self
            .read(caller, async |connection| {
                self.admits(connection, caller, project).await
            })
            .await?
        {
            return Err(denied(attachment));
        }
        let mut writer = self.writer.lock().await?;
        self.begin_in(&mut writer, attachment, caller, project)
            .await?
            .commit()
            .await
            .map_err(anyhow::Error::from)?;
        Ok(())
    }

    /// Serve one org or project route for `caller`.
    pub(crate) async fn handle(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: Value,
    ) -> Result<Value, Refusal> {
        use crate::platform_event::{self, Outcome};

        let command = platform_event::command(attachment.route.operation, *caller, &payload);
        if let Some(command) = &command {
            let active = self
                .read(caller, async |connection| {
                    Ok(crate::control_sql::login_matches_org(connection, self.org)
                        .await
                        .map_err(anyhow::Error::from)?)
                })
                .await?;
            if !active {
                return Err(denied(attachment));
            }
            let mut writer = self.writer.lock().await?;
            platform_event::record(&mut writer, self.org, command, Outcome::Started, None).await?;
        }
        let result = if attachment.route.handler == HostHandler::ControlExecution {
            self.execution
                .execute(
                    attachment,
                    caller,
                    payload,
                    command.as_ref(),
                    async |project| self.authorize_execution(attachment, caller, project).await,
                )
                .await
        } else {
            self.handle_command(attachment, caller, &payload.to_string(), command.as_ref())
                .await
        };
        if let (Some(command), Err(error)) = (&command, &result) {
            let outcome = match error {
                Refusal::Failed(_) => {
                    Outcome::Failed("Control could not dispatch the lifecycle command.")
                }
                Refusal::Declared(_) | Refusal::Delivery(_) => Outcome::Refused,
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
                let project = parse::<ProjectTarget, _>(payload)?.project;
                self.read(caller, async |connection| {
                    self.admits(connection, caller, Some(&project)).await
                })
                .await?
            }
            HostRouteAuthority::OrgOrProjectAdmin => {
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
                                .await
                                .map_err(identity_refusal)?
                                .is_empty(),
                        )
                    }),
                )
                .await?
            }
            authority @ (HostRouteAuthority::Member
            | HostRouteAuthority::Admin
            | HostRouteAuthority::Granted) => {
                return Err(Refusal::Failed(anyhow::anyhow!(
                    "the control host does not admit the authority {authority:?}"
                )));
            }
        };
        if !admitted {
            return Err(denied(attachment));
        }
        match attachment.route.handler {
            HostHandler::OperationJob => {
                self.operation_job(attachment, caller, payload, command)
                    .await
            }
            HostHandler::IntegrationAdministration => {
                self.integration_administration(attachment, caller, payload)
                    .await
            }
            HostHandler::UserList => {
                let page = control_page(payload, attachment, caller, self.org, None)?;
                let users = self
                    .read(caller, async |connection| {
                        org_users_page(
                            connection,
                            self.org,
                            page.after(0),
                            page.after_principal(),
                            page.read_limit(),
                        )
                        .await
                        .map_err(identity_refusal)
                    })
                    .await?;
                let (users, next_cursor, total) =
                    page.answer(users, |row| json!([row.email, row.principal_id]));
                Ok(serde_json::to_value(UserListResult {
                    users: users
                        .into_iter()
                        .map(|row| UserListResultUser {
                            principal_id: row.principal_id.to_string(),
                            email: row.email,
                            display_name: row.display_name,
                            status: row.status,
                            principal_status: row.principal_status,
                            org_admin: row.org_admin,
                        })
                        .collect(),
                    next_cursor,
                    total,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::ProjectList => {
                let page = control_page(payload, attachment, caller, self.org, None)?;
                let projects = self
                    .read(caller, async |connection| {
                        org_projects_page(connection, self.org, page.after(0), page.read_limit())
                            .await
                            .map_err(identity_refusal)
                    })
                    .await?;
                let (projects, next_cursor, total) = page.answer(projects, |row| json!([row.name]));
                Ok(serde_json::to_value(ProjectListResult {
                    projects: projects
                        .into_iter()
                        .map(|row| list_name(row.name.to_string(), &row.state))
                        .collect::<anyhow::Result<_>>()?,
                    next_cursor,
                    total,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::UserCreate => self.create_user(attachment, caller, payload).await,
            HostHandler::UserInvite => self.invite(attachment, caller, payload).await,
            HostHandler::UserDisable => self.disable_user(payload).await,
            HostHandler::UserActivate => {
                let principal = principal(payload)?;
                self.authority_write(
                    attachment,
                    caller,
                    &principal,
                    None,
                    Projection::None,
                    async |connection| {
                        reactivate_org_membership(connection, &principal, self.org).await
                    },
                )
                .await?;
                Ok(serde_json::to_value(UserActivateResult {
                    principal_id: principal.to_string(),
                    status: "active".into(),
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::UserDeactivate => {
                let principal = principal(payload)?;
                self.authority_write(
                    attachment,
                    caller,
                    &principal,
                    None,
                    Projection::Org,
                    async |connection| {
                        deactivate_org_membership(connection, &principal, self.org).await
                    },
                )
                .await?;
                Ok(serde_json::to_value(UserActivateResult {
                    principal_id: principal.to_string(),
                    status: "inactive".into(),
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::OrgAdminGrant => {
                let principal = principal(payload)?;
                self.authority_write(
                    attachment,
                    caller,
                    &principal,
                    None,
                    Projection::Org,
                    async |connection| grant_org_admin(connection, &principal, self.org).await,
                )
                .await?;
                Ok(serde_json::to_value(OrgAdminGrantResult {
                    principal_id: principal.to_string(),
                    org_admin: true,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::OrgAdminRevoke => {
                let principal = principal(payload)?;
                self.authority_write(
                    attachment,
                    caller,
                    &principal,
                    None,
                    Projection::Org,
                    async |connection| revoke_org_admin(connection, &principal, self.org).await,
                )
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
                )?;
                let envs = self
                    .read(caller, async |connection| {
                        project_envs_page(
                            connection,
                            self.org,
                            &request.project,
                            page.after(0),
                            page.read_limit(),
                        )
                        .await
                        .map_err(identity_refusal)
                    })
                    .await?;
                let (envs, next_cursor, total) = page.answer(envs, |row| json!([row.name]));
                Ok(serde_json::to_value(EnvListResult {
                    envs: envs
                        .into_iter()
                        .map(|row| list_name(row.name.to_string(), &row.state))
                        .collect::<anyhow::Result<_>>()?,
                    next_cursor,
                    total,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::EnvStatus => {
                let request: EnvRequest = parse(payload)?;
                if !self
                    .read(caller, async |connection| {
                        project_envs(connection, self.org, &request.project)
                            .await
                            .map_err(identity_refusal)
                    })
                    .await?
                    .iter()
                    .any(|entry| entry.name == request.env)
                {
                    return Err(Refusal::from(DeclaredRefusal::EnvNotFound {
                        field: json!("env"),
                    }));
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
                )?;
                let env = request
                    .env
                    .as_str()
                    .map(str::parse::<wamn_registry::EnvName>)
                    .transpose()
                    .map_err(|_| {
                        Refusal::from(DeclaredRefusal::InvalidInput {
                            field: json!("env"),
                        })
                    })?;
                let members = self
                    .read(caller, async |connection| {
                        project_members_page(
                            connection,
                            self.org,
                            &request.project,
                            env.as_ref(),
                            page.after(0),
                            page.after_principal(),
                            page.read_limit(),
                        )
                        .await
                        .map_err(identity_refusal)
                    })
                    .await?;
                let (members, next_cursor, total) =
                    page.answer(members, |row| json!([row.email, row.principal_id]));
                Ok(serde_json::to_value(MemberListResult {
                    members: members
                        .into_iter()
                        .map(|row| MemberListResultMember {
                            principal_id: row.principal_id.to_string(),
                            email: row.email,
                            display_name: row.display_name,
                            org_admin: row.org_admin,
                            project_admin: row.project_admin,
                            envs: row.envs.into_iter().map(|env| env.to_string()).collect(),
                        })
                        .collect(),
                    next_cursor,
                    total,
                })
                .map_err(anyhow::Error::from)?)
            }
            HostHandler::MemberGrant => {
                let request: MemberGrantRequest = parse(payload)?;
                let principal = parse_principal(&request.principal_id)?;
                self.authority_write(
                    attachment,
                    caller,
                    &principal,
                    Some(&request.project),
                    Projection::Env(&request.project, &request.env),
                    async |connection| {
                        grant_member(
                            connection,
                            &principal,
                            self.org,
                            &request.project,
                            &request.env,
                        )
                        .await
                    },
                )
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
                self.authority_write(
                    attachment,
                    caller,
                    &principal,
                    Some(&request.project),
                    Projection::Env(&request.project, &request.env),
                    async |connection| {
                        revoke_member(
                            connection,
                            &principal,
                            self.org,
                            &request.project,
                            &request.env,
                        )
                        .await
                    },
                )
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
                self.authority_write(
                    attachment,
                    caller,
                    &principal,
                    Some(&request.project),
                    Projection::Project(&request.project),
                    async |connection| {
                        grant_project_admin(connection, &principal, self.org, &request.project)
                            .await
                    },
                )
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
                self.authority_write(
                    attachment,
                    caller,
                    &principal,
                    Some(&request.project),
                    Projection::Project(&request.project),
                    async |connection| {
                        revoke_project_admin(connection, &principal, self.org, &request.project)
                            .await
                    },
                )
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
                let project = request.project.parse().map_err(|_| {
                    Refusal::from(DeclaredRefusal::InvalidInput {
                        field: json!("project"),
                    })
                })?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self.begin(&mut writer, attachment, caller).await?;
                create_project(&mut transaction, self.org, &project)
                    .await
                    .map_err(identity_refusal)?;
                transaction.commit().await.map_err(anyhow::Error::from)?;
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
            status_envs(&mut transaction, self.org, project, env)
                .await
                .map_err(identity_refusal)?;
        }
        let mut before =
            crate::control_sql::status_mirrors(&mut transaction, self.org, project_scope, env)
                .await
                .map_err(anyhow::Error::from)?;
        transaction.commit().await.map_err(anyhow::Error::from)?;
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
            let envs = status_envs(&mut transaction, self.org, project, env)
                .await
                .map_err(identity_refusal)?;
            set_env_status(&mut transaction, self.org, project, &envs, status)
                .await
                .map_err(identity_refusal)?;
        } else {
            let updated =
                crate::control_sql::set_project_status(&mut transaction, self.org, project, status)
                    .await
                    .map_err(anyhow::Error::from)?;
            if !updated {
                return Err(Refusal::from(DeclaredRefusal::ProjectNotFound {
                    field: json!("project"),
                }));
            }
        }
        let mirrors =
            crate::control_sql::status_mirrors(&mut transaction, self.org, project_scope, env)
                .await
                .map_err(anyhow::Error::from)?;
        let stable = before.len() == mirrors.len()
            && before.iter().zip(&mirrors).all(|(old, new)| {
                old.project == new.project && old.env == new.env && old.instance == new.instance
            });
        if !stable {
            return Err(anyhow::anyhow!("project deployment changed during status update").into());
        }
        transaction.commit().await.map_err(anyhow::Error::from)?;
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
        for mirror in mirrors {
            self.identity
                .refresh_nats(&wamn_identity_protocol::nats::RefreshAccount {
                    env: mirror.env.clone(),
                })
                .await?;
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
        Ok(
            wamn_identity::identity::transaction::read_pool(self.control, caller)
                .await
                .map_err(anyhow::Error::from)?,
        )
    }

    async fn read<T>(
        &self,
        caller: &PrincipalId,
        work: impl AsyncFnOnce(&mut Client) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let mut transaction = self.read_transaction(caller).await?;
        let value = work(&mut transaction).await?;
        transaction.commit().await.map_err(anyhow::Error::from)?;
        Ok(value)
    }

    async fn authority_write(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        principal: &PrincipalId,
        project: Option<&ProjectId>,
        projection: Projection<'_>,
        write: impl AsyncFnOnce(&mut Client) -> Result<(), IdentityError>,
    ) -> Result<(), Refusal> {
        {
            let mut writer = self.writer.lock().await?;
            let mut transaction = self
                .begin_in(&mut writer, attachment, caller, project)
                .await?;
            write(&mut transaction).await.map_err(identity_refusal)?;
            transaction.commit().await.map_err(anyhow::Error::from)?;
        }

        let project_envs = match projection {
            Projection::None => return Ok(()),
            Projection::Org => self.project_envs(caller, None).await?,
            Projection::Project(project) => self.project_envs(caller, Some(project)).await?,
            Projection::Env(project, env) => vec![(project.clone(), env.clone())],
        };
        let mut writer = self.writer.lock().await?;
        self.write_apps(&mut writer, attachment, caller, principal, &project_envs)
            .await
    }

    /// Every current environment of the selected target.
    async fn project_envs(
        &self,
        caller: &PrincipalId,
        project: Option<&wamn_registry::ProjectId>,
    ) -> Result<Vec<(wamn_registry::ProjectId, wamn_registry::EnvName)>, Refusal> {
        self.read(caller, async |connection| {
            org_project_envs(connection, self.org, project)
                .await
                .map_err(identity_refusal)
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
        let mut system = writer.begin().await.map_err(anyhow::Error::from)?;
        wamn_postgres::bind_transaction_identity(
            &mut system,
            caller,
            "",
            "",
            Some(attachment.operation.as_str()),
            None,
        )
        .await
        .map_err(anyhow::Error::from)?;
        wamn_identity::identity::org::lock_membership(&mut system, principal, self.org)
            .await
            .map_err(identity_refusal)?;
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
        system.commit().await.map_err(anyhow::Error::from)?;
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
        let mut transaction = writer.begin().await.map_err(anyhow::Error::from)?;
        wamn_postgres::bind_transaction_identity(
            &mut transaction,
            caller,
            "",
            "",
            Some(attachment.operation.as_str()),
            None,
        )
        .await
        .map_err(anyhow::Error::from)?;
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
            Some(project) => is_project_admin(client, caller, self.org, project)
                .await
                .map_err(identity_refusal),
            None => is_org_admin(client, caller, self.org)
                .await
                .map_err(identity_refusal),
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

fn page_order(handler: HostHandler) -> Order {
    match handler {
        HostHandler::ControlMine | HostHandler::ProjectList => Order::Project,
        HostHandler::EnvList => Order::Env,
        HostHandler::UserList | HostHandler::MemberList => Order::Principal,
        _ => unreachable!("paged control route {handler:?} needs a comparison order"),
    }
}

/// Bind a list cursor to this operation and the current authorization target.
pub(crate) fn control_page(
    payload: &str,
    attachment: &HostAttachment,
    caller: &PrincipalId,
    org: &wamn_registry::OrgId,
    project: Option<&wamn_registry::ProjectId>,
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
                return Err(Refusal::from(DeclaredRefusal::InvalidInput {
                    field: json!("env"),
                }));
            }
        };
        target["env"] = env;
    }
    ListPage::new(
        &input,
        attachment.operation.as_str(),
        target,
        page_order(attachment.route.handler),
    )
    .map_err(identity_refusal)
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
    Refusal::from(DeclaredRefusal::AppWriteIncomplete {
        env: json!(format!("{project}/{env}")),
        completed: Some(json!(completed)),
    })
}

fn list_name(name: String, state: &str) -> anyhow::Result<EnvListResultEnv> {
    let state = match state {
        "active" => EnvListResultEnvState::Active,
        "inactive" => EnvListResultEnvState::Inactive,
        _ => anyhow::bail!("unexpected list state {state} for {name}"),
    };
    Ok(EnvListResultEnv { name, state })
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
        let control = wamn_routes::HostRouteSet::Control;
        let openapi = control.openapi();
        let paged = control.attachments().filter_map(|(_, attachment)| {
            let route = &attachment.definition["route"];
            let path = route["path"].as_str()?;
            let method = route["method"].as_str()?.to_ascii_lowercase();
            let parameters = openapi["paths"][path][method]["parameters"].as_array()?;
            let declares = |name| parameters.iter().any(|parameter| parameter["name"] == name);
            (declares("limit") || declares("cursor")).then_some((attachment, declares("project")))
        });
        let mut paged = paged.peekable();
        assert!(
            paged.peek().is_some(),
            "the control API declares pagination"
        );
        let project: ProjectId = "widgets".parse().unwrap();
        for (attachment, uses_project) in paged {
            let project = uses_project.then_some(&project);
            let page = control_page(
                "{\"limit\":1}",
                attachment,
                &principal,
                &"acme".parse().unwrap(),
                project,
            )
            .unwrap();
            let key = match page_order(attachment.route.handler) {
                Order::Project => json!(["widgets"]),
                Order::Env => json!(["dev"]),
                Order::Principal => json!(["a@example.invalid", principal]),
            };
            let (_, next_cursor, total) = page.answer(vec![key.clone(), key], Clone::clone);
            assert_eq!(total, None);
            let request = json!({"cursor":next_cursor}).to_string();
            assert!(
                control_page(
                    &request,
                    attachment,
                    &principal,
                    &"other".parse().unwrap(),
                    project,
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
                    )
                    .is_err()
                );
            }
            let (_, next_cursor, total) = control_page(
                &request,
                attachment,
                &principal,
                &"acme".parse().unwrap(),
                project,
            )
            .unwrap()
            .answer(Vec::<Value>::new(), Clone::clone);
            assert_eq!(next_cursor, None);
            assert_eq!(total, None);
            for (input, field) in [
                ("{\"limit\":0}", "limit"),
                ("{\"cursor\":\"bad\"}", "cursor"),
            ] {
                assert!(
                    matches!(control_page(input, attachment, &principal, &"acme".parse().unwrap(), project),
                    Err(Refusal::Declared(refusal)) if matches!(
                        refusal.as_ref(),
                        DeclaredRefusal::InvalidInput { field: observed } if observed == &json!(field)
                    ))
                );
            }
            assert_eq!(
                control_page(
                    "{}",
                    attachment,
                    &principal,
                    &"acme".parse().unwrap(),
                    project,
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
            )
        };
        let key = json!(["a@example.invalid", principal.to_string().as_str()]);
        let (_, cursor, _) = page("{\"limit\":1,\"env\":\"dev\"}")
            .unwrap()
            .answer(vec![key.clone(), key], Clone::clone);
        assert!(page(&json!({"cursor": cursor, "env": "dev"}).to_string()).is_ok());
        for request in [
            json!({"cursor": cursor, "env": "prod"}),
            json!({"cursor": cursor}),
        ] {
            assert!(matches!(
                page(&request.to_string()),
                Err(Refusal::Declared(refusal)) if matches!(
                        refusal.as_ref(),
                        DeclaredRefusal::InvalidInput { field: observed } if observed == &json!("cursor")
                    )
            ));
        }
        for input in ["{\"env\":null}", "{\"env\":1}"] {
            assert!(matches!(
                page(input),
                Err(Refusal::Declared(refusal)) if matches!(
                        refusal.as_ref(),
                        DeclaredRefusal::InvalidInput { field: observed } if observed == &json!("env")
                    )
            ));
        }
        assert!(matches!(
            control_page(
                "{\"env\":\"dev\"}",
                attachment(HostHandler::EnvList),
                &principal,
                &"acme".parse().unwrap(),
                Some(&"widgets".parse().unwrap()),
            ),
            Err(Refusal::Delivery(DeliveryError::InvalidPayload))
        ));
    }
}
