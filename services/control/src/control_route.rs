//! The org and project routes of the control serving root
//! (docs/architecture/execution.md#host-run-routes).
//!
//! Org routes need a current `org-admin` grant in the token's org. User lists
//! and user access also admit callers who administer a project. A project
//! route needs an org or project admin grant for the named project. A write runs in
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
//! Every authority mutation commits system state first. Projection locks the
//! org membership and reads authority for every target environment. It commits
//! the system read and releases the lock before the first project write.
//! The route reports success after every environment completes.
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
use wamn_registry::{EnvName, OrgId, ProjectId};
use wamn_routes::HostOperation;
use wamn_routes::HostRouteAuthority;
use wamn_routes::host_operations as routes;
use wamn_routes::host_wire::{
    DeclaredRefusal, EnvDocumentResult, EnvListResult, EnvListResultEnv, EnvListResultEnvState,
    MemberGrantResult, MemberListResult, MemberListResultMember, OrgAdminGrantResult,
    ProjectAdminGrantResult, ProjectCreated, ProjectListResult, ProjectListResultProject,
    ProjectStatus, UserAccessRequest, UserActivateResult, UserListResult,
};
use wamn_routes::{HostAttachment, HostRouteContract};
mod connection_test;
pub(crate) mod integration;
pub(crate) mod oauth_authorization;
mod oauth_authorization_store;
pub(crate) mod oauth_callback;
pub(crate) mod operations;
pub(crate) mod users;

use anyhow::Context as _;
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use wamn_app::native_routes::{DeliveryError, PermissionDenial, Refusal, parse, parse_route};
use wamn_authentication::administration::{
    AppTarget, VersionedProjectAuthority, read_project_authority, require_platform_rows,
    write_env_status,
};
use wamn_authentication::identity_error::{IdentityError, IdentityRefusal};
use wamn_env::env_org::{create_project, org_project_envs, set_env_status, status_envs};
use wamn_env::registry::configuration::{ActiveTargetError, read_document};
use wamn_env::status;
use wamn_identity::control_admission;
use wamn_identity::identity::app::write_project_authority;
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
use crate::platform_event::{self, Command, Outcome};
use crate::writer::Writer;

pub(crate) fn invalid_input(field: impl Into<String>) -> Refusal {
    DeclaredRefusal::InvalidInput {
        field: Value::String(field.into()),
        message: None,
    }
    .into()
}

pub(crate) fn decode_route<'de, I: DeserializeOwned, O: Serialize>(
    route: &HostRouteContract<I, O>,
    input: impl Deserializer<'de>,
) -> Result<I, Refusal> {
    let mut track = serde_path_to_error::Track::new();
    let parsed = route.parse(serde_path_to_error::Deserializer::new(input, &mut track));
    parsed.map_err(|error| {
        if let Some(field) = track.path().iter().next() {
            return invalid_input(field.to_string());
        }
        // Serde reports a missing member on the object itself.
        let message = error.to_string();
        let field = message
            .strip_prefix("missing field `")
            .and_then(|message| message.split_once('`'))
            .map_or("value", |(field, _)| field);
        invalid_input(field)
    })
}

/// A refusal of the identity writes is the declared error of the route, with
/// the input member it names in `field`. Any other error is a failure.
pub(super) fn identity_refusal(error: IdentityError) -> Refusal {
    Refusal::from(match error.refusal() {
        Some(IdentityRefusal::Invalid(field)) => DeclaredRefusal::InvalidInput {
            field: json!(field),
            message: None,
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
                message: None,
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
                    message: None,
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
    #[serde(rename = "source_env")]
    _source_env: Option<EnvName>,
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

    async fn begin_command(
        &self,
        command: Option<&Command>,
        started: &mut bool,
    ) -> Result<(), Refusal> {
        let Some(command) = command else {
            return Ok(());
        };
        let mut writer = self.writer.lock().await?;
        platform_event::record(&mut writer, self.org, command, Outcome::Started, None).await?;
        *started = true;
        Ok(())
    }

    /// Serve one org or project route for `caller`.
    pub(crate) async fn handle(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: Value,
    ) -> Result<Value, Refusal> {
        if attachment.route.operation == HostOperation::UserAccess {
            return self.user_access(attachment, caller, &payload).await;
        }
        let command = platform_event::command(attachment.route.operation.name(), *caller, &payload);
        if command.is_some() {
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
        }
        let mut started = false;
        let result = if matches!(
            attachment.route.operation,
            HostOperation::EnvConfigure
                | HostOperation::ProjectEnvDeactivate
                | HostOperation::EnvOperationStatus
                | HostOperation::ServicePrincipalCreate
                | HostOperation::ServicePrincipalDisable
                | HostOperation::PatIssue
                | HostOperation::PatList
                | HostOperation::PatRevoke
                | HostOperation::ApiServiceCreate
        ) {
            self.execution
                .execute(
                    attachment,
                    caller,
                    payload,
                    command.as_ref(),
                    async |project| self.authorize_execution(attachment, caller, project).await,
                    async || self.begin_command(command.as_ref(), &mut started).await,
                )
                .await
        } else {
            self.handle_command(attachment, caller, payload, command.as_ref(), &mut started)
                .await
        };
        if let (true, Some(command), Err(error)) = (started, &command, &result) {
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

    async fn authorize_command(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &Value,
    ) -> Result<(), Refusal> {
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
            HostRouteAuthority::OrgOrProjectAdmin => {
                return self
                    .read(caller, async |connection| {
                        self.org_admin_scope(connection, attachment, caller).await
                    })
                    .await
                    .map(|_| ());
            }
            authority @ (HostRouteAuthority::Member
            | HostRouteAuthority::Admin
            | HostRouteAuthority::Granted) => {
                return Err(Refusal::Failed(anyhow::anyhow!(
                    "the control host does not admit the authority {authority:?}"
                )));
            }
        };
        if admitted {
            Ok(())
        } else {
            Err(denied(attachment))
        }
    }

    async fn handle_command(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: Value,
        command: Option<&Command>,
        started: &mut bool,
    ) -> Result<Value, Refusal> {
        let authorization = match self.authorize_command(attachment, caller, &payload).await {
            Err(error @ Refusal::Delivery(DeliveryError::InvalidPayload)) => return Err(error),
            Err(error) if command.is_none() => return Err(error),
            result => result,
        };
        match attachment.route.operation {
            HostOperation::CaptureGapRecover
            | HostOperation::CaptureGapClose
            | HostOperation::AppStop
            | HostOperation::AppDeploy
            | HostOperation::AppRollback
            | HostOperation::SchemaDiff
            | HostOperation::SchemaApply
            | HostOperation::SchemaReset
            | HostOperation::OperationStatus => {
                self.operation_job(
                    attachment,
                    caller,
                    &payload,
                    command,
                    started,
                    authorization,
                )
                .await
            }
            HostOperation::IntegrationTypeList
            | HostOperation::ExternalSystemWrite
            | HostOperation::ExternalSystemList
            | HostOperation::ExternalSystemDelete
            | HostOperation::ConnectionWrite
            | HostOperation::ConnectionAuthorize
            | HostOperation::ConnectionCopy
            | HostOperation::ConnectionSetCredential
            | HostOperation::ConnectionDeactivate
            | HostOperation::ConnectionActivate
            | HostOperation::ConnectionList
            | HostOperation::ConnectionEvents
            | HostOperation::ConnectionGet => {
                self.integration_administration(attachment, caller, payload)
                    .await
            }
            HostOperation::ConnectionTest => {
                self.connection_test(attachment, caller, payload).await
            }
            HostOperation::UserList => {
                let page = control_page(&payload, attachment, caller, self.org)?.page;
                let users = self
                    .read(caller, async |connection| {
                        org_users_page(
                            connection,
                            self.org,
                            page.after(0),
                            page.after_principal(),
                            page.read_limit(),
                            None,
                        )
                        .await
                        .map_err(identity_refusal)
                    })
                    .await?;
                let (users, next_cursor, total) =
                    page.answer(users, |row| json!([row.email, row.principal_id]));
                Ok(routes::USER_LIST
                    .answer(UserListResult {
                        users: users.into_iter().map(users::user_result).collect(),
                        next_cursor,
                        total,
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::ProjectList => {
                let page = control_page(&payload, attachment, caller, self.org)?.page;
                let projects = self
                    .read(caller, async |connection| {
                        org_projects_page(connection, self.org, page.after(0), page.read_limit())
                            .await
                            .map_err(identity_refusal)
                    })
                    .await?;
                let (projects, next_cursor, total) = page.answer(projects, |row| json!([row.name]));
                Ok(routes::PROJECT_LIST
                    .answer(ProjectListResult {
                        projects: projects
                            .into_iter()
                            .map(|row| ProjectListResultProject {
                                name: row.name,
                                active: row.active,
                            })
                            .collect(),
                        next_cursor,
                        total,
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::UserCreate => self.create_user(attachment, caller, &payload).await,
            HostOperation::UserInvite => self.invite(attachment, caller, &payload).await,
            HostOperation::UserDisable => self.disable_user(&payload).await,
            HostOperation::UserActivate => {
                let request = parse_route(&routes::USER_ACTIVATE, &payload)?;
                let principal = parse_principal(&request.principal_id)?;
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
                Ok(routes::USER_ACTIVATE
                    .answer(UserActivateResult {
                        principal_id: principal.to_string(),
                        status: "active".into(),
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::UserDeactivate => {
                let request = parse_route(&routes::USER_DEACTIVATE, &payload)?;
                let principal = parse_principal(&request.principal_id)?;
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
                Ok(routes::USER_DEACTIVATE
                    .answer(UserActivateResult {
                        principal_id: principal.to_string(),
                        status: "inactive".into(),
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::OrgAdminGrant => {
                let request = parse_route(&routes::ORG_ADMIN_GRANT, &payload)?;
                let principal = parse_principal(&request.principal_id)?;
                self.authority_write(
                    attachment,
                    caller,
                    &principal,
                    None,
                    Projection::Org,
                    async |connection| grant_org_admin(connection, &principal, self.org).await,
                )
                .await?;
                Ok(routes::ORG_ADMIN_GRANT
                    .answer(OrgAdminGrantResult {
                        principal_id: principal.to_string(),
                        org_admin: true,
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::OrgAdminRevoke => {
                let request = parse_route(&routes::ORG_ADMIN_REVOKE, &payload)?;
                let principal = parse_principal(&request.principal_id)?;
                self.authority_write(
                    attachment,
                    caller,
                    &principal,
                    None,
                    Projection::Org,
                    async |connection| revoke_org_admin(connection, &principal, self.org).await,
                )
                .await?;
                Ok(routes::ORG_ADMIN_REVOKE
                    .answer(OrgAdminGrantResult {
                        principal_id: principal.to_string(),
                        org_admin: false,
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::EnvDocument => {
                let request = decode_route(&routes::ENV_DOCUMENT, &payload)?;
                let document = self
                    .read(caller, async |connection| {
                        read_document(connection, self.org, &request.env)
                            .await
                            .map_err(|error| {
                                if error.is::<ActiveTargetError>() {
                                    DeclaredRefusal::NotFound {
                                        field: json!("target"),
                                    }
                                    .into()
                                } else {
                                    Refusal::from(error)
                                }
                            })?
                            .ok_or_else(|| DeclaredRefusal::EnvNotFound { field: json!("env") }.into())
                    })
                    .await?;
                let document = serde_json::to_value(document).map_err(anyhow::Error::from)?;
                Ok(routes::ENV_DOCUMENT
                    .answer(EnvDocumentResult(document))
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::EnvList => {
                let ControlPage { page, project, .. } =
                    control_page(&payload, attachment, caller, self.org)?;
                let project = project.expect("env.list requires a project");
                let envs = self
                    .read(caller, async |connection| {
                        project_envs_page(
                            connection,
                            self.org,
                            &project,
                            page.after(0),
                            page.read_limit(),
                        )
                        .await
                        .map_err(identity_refusal)
                    })
                    .await?;
                let (envs, next_cursor, total) = page.answer(envs, |row| json!([row.name]));
                Ok(routes::ENV_LIST
                    .answer(EnvListResult {
                        envs: envs
                            .into_iter()
                            .map(|row| list_name(row.name.to_string(), &row.state))
                            .collect::<anyhow::Result<_>>()?,
                        next_cursor,
                        total,
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::EnvStatus => {
                let request = parse_route(&routes::ENV_STATUS, &payload)?;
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
                let status = crate::env_status::read(
                    &self.execution.handlers.kubernetes,
                    &namespace,
                    self.org,
                    &request.project,
                    &request.env,
                )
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
                Ok(routes::ENV_STATUS
                    .answer(result)
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::MemberList => {
                let ControlPage { page, project, env } =
                    control_page(&payload, attachment, caller, self.org)?;
                let project = project.expect("member.list requires a project");
                let members = self
                    .read(caller, async |connection| {
                        project_members_page(
                            connection,
                            self.org,
                            &project,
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
                Ok(routes::MEMBER_LIST
                    .answer(MemberListResult {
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
            HostOperation::MemberGrant => {
                let request = parse_route(&routes::MEMBER_GRANT, &payload)?;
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
                Ok(routes::MEMBER_GRANT
                    .answer(MemberGrantResult {
                        principal_id: principal.to_string(),
                        project: request.project.to_string(),
                        env: request.env.to_string(),
                        member: true,
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::MemberRevoke => {
                let request = parse_route(&routes::MEMBER_REVOKE, &payload)?;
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
                Ok(routes::MEMBER_REVOKE
                    .answer(MemberGrantResult {
                        principal_id: principal.to_string(),
                        project: request.project.to_string(),
                        env: request.env.to_string(),
                        member: false,
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::ProjectAdminGrant => {
                let request = parse_route(&routes::PROJECT_ADMIN_GRANT, &payload)?;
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
                Ok(routes::PROJECT_ADMIN_GRANT
                    .answer(ProjectAdminGrantResult {
                        principal_id: principal.to_string(),
                        project: request.project.to_string(),
                        project_admin: true,
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::ProjectAdminRevoke => {
                let request = parse_route(&routes::PROJECT_ADMIN_REVOKE, &payload)?;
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
                Ok(routes::PROJECT_ADMIN_REVOKE
                    .answer(ProjectAdminGrantResult {
                        principal_id: principal.to_string(),
                        project: request.project.to_string(),
                        project_admin: false,
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::EnvActivate | HostOperation::EnvDeactivate => {
                let active = attachment.route.operation == HostOperation::EnvActivate;
                let route = if active {
                    &routes::ENV_ACTIVATE
                } else {
                    &routes::ENV_DEACTIVATE
                };
                let request = parse_route(route, &payload)?;
                self.set_status(
                    attachment,
                    caller,
                    &request.project,
                    Some(&request.env),
                    active,
                )
                .await?;
                Ok(route
                    .answer(wamn_routes::host_wire::EnvStatus {
                        project: request.project,
                        env: request.env,
                        status: status_literal(active),
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::ProjectActivate | HostOperation::ProjectDeactivate => {
                let active = attachment.route.operation == HostOperation::ProjectActivate;
                let route = if active {
                    &routes::PROJECT_ACTIVATE
                } else {
                    &routes::PROJECT_DEACTIVATE
                };
                let request = parse_route(route, &payload)?;
                self.set_status(attachment, caller, &request.project, None, active)
                    .await?;
                Ok(route
                    .answer(ProjectStatus {
                        project: request.project,
                        status: status_literal(active),
                    })
                    .map_err(anyhow::Error::from)?)
            }
            HostOperation::ProjectCreate => {
                let request = parse_route(&routes::PROJECT_CREATE, &payload)?;
                let project = request.project.parse().map_err(|_| {
                    Refusal::from(DeclaredRefusal::InvalidInput {
                        field: json!("project"),
                        message: None,
                    })
                })?;
                let mut writer = self.writer.lock().await?;
                let mut transaction = self.begin(&mut writer, attachment, caller).await?;
                create_project(&mut transaction, self.org, &project)
                    .await
                    .map_err(identity_refusal)?;
                transaction.commit().await.map_err(anyhow::Error::from)?;
                Ok(routes::PROJECT_CREATE
                    .answer(ProjectCreated { project })
                    .map_err(anyhow::Error::from)?)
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
        active: bool,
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

        // Finish pending revocations before making the project or environment active again.
        if active {
            self.refresh_nats_revocations(env, &before).await?;
        }
        let activation_logins = if active {
            Some(logins)
        } else {
            for mirror in &mut before {
                mirror.active = false;
            }
            self.write_statuses(attachment, caller, &before, logins?)
                .await?;
            None
        };

        let mut transaction = self.begin(&mut writer, attachment, caller).await?;
        if let Some(env) = env {
            let envs = status_envs(&mut transaction, self.org, project, env)
                .await
                .map_err(identity_refusal)?;
            set_env_status(&mut transaction, self.org, project, &envs, active)
                .await
                .map_err(identity_refusal)?;
        } else {
            let updated =
                crate::control_sql::set_project_status(&mut transaction, self.org, project, active)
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
        } else {
            self.refresh_nats_revocations(env, &mirrors).await?;
        }
        Ok(())
    }

    async fn refresh_nats_revocations(
        &self,
        env: Option<&wamn_registry::EnvName>,
        mirrors: &[crate::control_sql::StatusMirror],
    ) -> Result<(), Refusal> {
        let mirrors = if env.is_some() { &[] } else { mirrors };
        for env in env
            .into_iter()
            .chain(mirrors.iter().map(|mirror| &mirror.env))
        {
            self.identity
                .refresh_nats(&wamn_identity_protocol::nats::RefreshAccount { env: env.clone() })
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
                active,
                ..
            } = mirror;
            match write_status(login, attachment, caller, *active).await {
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
        self.write_apps(attachment, caller, principal, &project_envs)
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

    /// Read authority under the membership lock and project it after commit.
    async fn write_apps(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        principal: &PrincipalId,
        project_envs: &[(wamn_registry::ProjectId, wamn_registry::EnvName)],
    ) -> Result<(), Refusal> {
        let logins = self.logins(project_envs).await?;
        let mut system = self.control.begin().await.map_err(anyhow::Error::from)?;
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
        let mut authorities = Vec::with_capacity(project_envs.len());
        for (project, env) in project_envs {
            let target = AppTarget {
                org: self.org,
                project,
                env,
            };
            let authority = read_project_authority(&mut system, target, principal)
                .await
                .map_err(|error| {
                    tracing::warn!(%error, %project, %env, "an application authority read failed");
                    incomplete(project, env, &[])
                })?;
            authorities.push(authority);
        }
        system.commit().await.map_err(anyhow::Error::from)?;

        let mut completed = Vec::new();
        for (((project, env), login), authority) in project_envs.iter().zip(logins).zip(authorities)
        {
            match write_app(
                login,
                attachment.operation.as_str(),
                caller,
                principal,
                self.issuer,
                &authority,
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

    /// Admit an admin and report whether the caller administers the whole org.
    async fn org_admin_scope(
        &self,
        connection: &mut Client,
        attachment: &HostAttachment,
        caller: &PrincipalId,
    ) -> Result<bool, Refusal> {
        let org_admin = self.admits(connection, caller, None).await?;
        if control_admission::admits_member(org_admin, async {
            Ok::<_, Refusal>(
                !control_projects_page(connection, caller, self.org, None, Some(1))
                    .await
                    .map_err(identity_refusal)?
                    .is_empty(),
            )
        })
        .await?
        {
            Ok(org_admin)
        } else {
            Err(denied(attachment))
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
    login: ConnectionInput<'_>,
    operation: &str,
    caller: &PrincipalId,
    principal: &PrincipalId,
    issuer: &str,
    authority: &VersionedProjectAuthority,
) -> anyhow::Result<()> {
    let mut client = wamn_postgres::connect(login).await?;

    let result = async {
        let mut transaction = client.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut transaction,
            caller,
            "",
            "",
            Some(operation),
            None,
        )
        .await?;
        require_platform_rows(&mut transaction).await?;
        write_project_authority(&mut transaction, principal, issuer, authority).await?;
        transaction.commit().await?;
        anyhow::Ok(())
    }
    .await;
    drop(client);
    result
}

fn status_literal(active: bool) -> &'static str {
    if active { "active" } else { "inactive" }
}

/// One project database's admission mirror, in its own transaction on its
/// administration login.
async fn write_status(
    login: ConnectionInput<'_>,
    attachment: &HostAttachment,
    caller: &PrincipalId,
    active: bool,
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
        write_env_status(&mut transaction, active).await?;
        transaction.commit().await?;
        anyhow::Ok(())
    }
    .await;
    drop(client);
    result
}

pub(crate) fn page_order(handler: HostOperation) -> Order {
    match handler {
        HostOperation::ControlMine | HostOperation::ProjectList | HostOperation::UserAccess => {
            Order::Project
        }
        HostOperation::EnvList => Order::Env,
        HostOperation::UserList | HostOperation::MemberList => Order::Principal,
        _ => unreachable!("paged control route {handler:?} needs a comparison order"),
    }
}

/// Bind a list cursor to this operation and the current authorization target.
pub(crate) struct ControlPage {
    pub(crate) page: ListPage,
    project: Option<ProjectId>,
    env: Option<EnvName>,
}

fn decode_page<I: DeserializeOwned, O: Serialize>(
    route: &HostRouteContract<I, O>,
    input: &Value,
    member_env: bool,
) -> Result<I, Refusal> {
    let paging_field =
        |field: &str| matches!(field, "limit" | "cursor") || member_env && field == "env";
    decode_route(route, input).map_err(|error| {
        if matches!(&error, Refusal::Declared(refusal) if matches!(refusal.as_ref(),
            DeclaredRefusal::InvalidInput { field, .. } if field.as_str().is_some_and(paging_field)
        )) {
            return error;
        }
        Refusal::Delivery(DeliveryError::InvalidPayload)
    })
}

pub(crate) fn control_page(
    input: &Value,
    attachment: &HostAttachment,
    caller: &PrincipalId,
    org: &wamn_registry::OrgId,
) -> Result<ControlPage, Refusal> {
    let operation = attachment.route.operation;
    let (project, env, limit, cursor) = match operation {
        HostOperation::ControlMine | HostOperation::UserList | HostOperation::ProjectList => {
            let route = match operation {
                HostOperation::ControlMine => decode_page(&routes::CONTROL_MINE, input, false),
                HostOperation::UserList => decode_page(&routes::USER_LIST, input, false),
                _ => decode_page(&routes::PROJECT_LIST, input, false),
            };
            let request = route?;
            (None, None, request.limit, request.cursor)
        }
        HostOperation::EnvList => {
            let request = decode_page(&routes::ENV_LIST, input, false)?;
            (Some(request.project), None, request.limit, request.cursor)
        }
        HostOperation::MemberList => {
            let request = decode_page(&routes::MEMBER_LIST, input, true)?;
            (
                Some(request.project),
                request.env,
                request.limit,
                request.cursor,
            )
        }
        _ => return Err(Refusal::Delivery(DeliveryError::SourceNotFound)),
    };
    let invalid_env = || {
        Refusal::from(DeclaredRefusal::InvalidInput {
            field: json!("env"),
            message: None,
        })
    };
    let mut target =
        json!({"principal": caller.to_string().as_str(), "org": org, "project": project});
    if operation == HostOperation::MemberList {
        target["env"] = json!(env);
    }
    let page = ListPage::new(
        limit,
        cursor.as_deref(),
        attachment.operation.as_str(),
        target,
        page_order(operation),
    )
    .map_err(identity_refusal)?;
    let env = env
        .as_deref()
        .map(str::parse)
        .transpose()
        .map_err(|_| invalid_env())?;
    Ok(ControlPage { page, project, env })
}

fn user_access_page(
    request: &UserAccessRequest,
    attachment: &HostAttachment,
    caller: &PrincipalId,
    org: &OrgId,
    org_admin: bool,
) -> Result<(ListPage, bool), Refusal> {
    let binding = |scope| {
        json!({"principal": caller, "org": org, "project": request.project,
               "subject": request.principal_id, "org_admin": scope})
    };
    let page = |scope| {
        ListPage::new(
            request.limit,
            request.cursor.as_deref(),
            attachment.operation.as_str(),
            binding(scope),
            page_order(attachment.route.operation),
        )
    };
    match page(org_admin) {
        Ok(page) => Ok((page, false)),
        Err(error) => {
            if request.cursor.is_some()
                && let Ok(prior) = page(!org_admin)
            {
                return Ok((prior.restart(binding(org_admin)), true));
            }
            Err(identity_refusal(error))
        }
    }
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
    fn control_cursors_bind_the_org_and_project() {
        let principal: PrincipalId = "00000000-0000-0000-0000-000000000001".parse().unwrap();
        let control = wamn_routes::HostRouteSet::Control;
        let openapi = control.openapi();
        let paged = control.attachments().filter_map(|(_, attachment)| {
            let path = attachment.path()?;
            let method = attachment.method().to_ascii_lowercase();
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
            let page = |mut input: Value, org: &str, project: &ProjectId| {
                if uses_project {
                    input["project"] = json!(project);
                }
                let org = org.parse().unwrap();
                if attachment.route.operation == HostOperation::UserAccess {
                    input["principal_id"] = json!(principal);
                    let request = decode_route(&routes::USER_ACCESS, &input)?;
                    user_access_page(&request, attachment, &principal, &org, false)
                        .map(|(page, _)| page)
                } else {
                    control_page(&input, attachment, &principal, &org).map(|result| result.page)
                }
            };
            let first = page(json!({"limit": 1}), "acme", &project).unwrap();
            let key = match page_order(attachment.route.operation) {
                Order::Project => json!(["widgets"]),
                Order::Env => json!(["dev"]),
                Order::Principal => json!(["a@example.invalid", principal]),
            };
            let (_, cursor, _) = first.answer(vec![key.clone(), key], Clone::clone);
            let cursor = cursor.expect("a second row gives the test a cursor");
            let request = || json!({"cursor": cursor});
            assert!(page(request(), "acme", &project).is_ok());
            let refuses_cursor = |result: Result<ListPage, Refusal>| {
                assert!(matches!(result,
                    Err(Refusal::Declared(refusal)) if matches!(
                        refusal.as_ref(),
                        DeclaredRefusal::InvalidInput { field, .. } if field.as_str() == Some("cursor")
                    )
                ));
            };
            refuses_cursor(page(request(), "other", &project));
            if uses_project {
                refuses_cursor(page(request(), "acme", &"other".parse().unwrap()));
            }
        }
    }

    #[test]
    fn member_list_cursor_binds_the_env() {
        let principal: PrincipalId = "00000000-0000-0000-0000-000000000001".parse().unwrap();
        let attachment = |handler| {
            wamn_routes::HostRouteSet::Control
                .attachments()
                .find(|(_, attachment)| attachment.route.operation == handler)
                .unwrap()
                .1
        };
        let members = attachment(HostOperation::MemberList);
        let page = |mut payload: Value| {
            payload["project"] = json!("widgets");
            control_page(&payload, members, &principal, &"acme".parse().unwrap())
                .map(|result| result.page)
        };
        let key = json!(["a@example.invalid", principal.to_string().as_str()]);
        let (_, cursor, _) = page(json!({"limit": 1, "env": "dev"}))
            .unwrap()
            .answer(vec![key.clone(), key], Clone::clone);
        assert!(page(json!({"cursor": cursor, "env": "dev"})).is_ok());
        for request in [
            json!({"cursor": cursor, "env": "prod"}),
            json!({"cursor": cursor}),
        ] {
            assert!(matches!(
                page(request),
                Err(Refusal::Declared(refusal)) if matches!(
                        refusal.as_ref(),
                        DeclaredRefusal::InvalidInput { field: observed, .. } if observed == &json!("cursor")
                    )
            ));
        }
        for input in [json!({"env": null}), json!({"env": 1})] {
            assert!(matches!(
                page(input),
                Err(Refusal::Declared(refusal)) if matches!(
                        refusal.as_ref(),
                        DeclaredRefusal::InvalidInput { field: observed, .. } if observed == &json!("env")
                    )
            ));
        }
        assert!(matches!(
            control_page(
                &json!({"project": "widgets", "env": "dev"}),
                attachment(HostOperation::EnvList),
                &principal,
                &"acme".parse().unwrap(),
            ),
            Err(Refusal::Delivery(DeliveryError::InvalidPayload))
        ));
    }
}
