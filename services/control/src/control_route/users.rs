//! Control user routes and their identity adapter calls.

use anyhow::Context as _;
use serde_json::{Value, json};
use sqlx::PgConnection;
use wamn_app::native_routes::parse_route;
use wamn_authentication::identity_error::IdentityRefusal;
use wamn_identity::identity::org::{invite_member, org_users_page};
use wamn_identity::principal::require_user_contact;
use wamn_identity_client::users::{DisableOutcome, UserClient, UserRefused};
use wamn_identity_protocol::records::{MemberGrants, OrgUser};
use wamn_identity_protocol::{PrincipalId, wire::UserResponse};
use wamn_routes::host_wire::DeclaredRefusal;
use wamn_routes::host_wire::{
    UserAccessResult, UserActivateResult, UserCreateResult, UserInviteResult, UserListResultUser,
};
use wamn_routes::{HostAttachment, host_operations as routes};

use super::{
    ControlRoutes, Refusal, decode_route, identity_refusal, parse_principal, user_access_page,
};

impl ControlRoutes<'_> {
    pub(super) async fn user_access(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &Value,
    ) -> Result<Value, Refusal> {
        let result = self
            .read(caller, async |connection| {
                let org_admin = self.org_admin_scope(connection, attachment, caller).await?;
                let request = decode_route(&routes::USER_ACCESS, payload)?;
                let (page, restarted) =
                    user_access_page(&request, attachment, caller, self.org, org_admin)?;
                let user = org_users_page(
                    connection,
                    self.org,
                    None,
                    None,
                    None,
                    Some(&request.principal_id),
                )
                .await
                .map_err(identity_refusal)?
                .into_iter()
                .next()
                .map(user_result);
                let projects = if user.is_some() {
                    crate::control_sql::user_access_projects(
                        connection, self.org, caller, &request, org_admin, &page,
                    )
                    .await
                    .context("read projects for the selected user")?
                } else {
                    Vec::new()
                };
                let (projects, next_cursor, total) =
                    page.answer(projects, |row| json!([row.project]));
                Ok(UserAccessResult {
                    user,
                    projects,
                    next_cursor,
                    total,
                    restarted,
                })
            })
            .await?;
        Ok(routes::USER_ACCESS
            .answer(result)
            .map_err(anyhow::Error::from)?)
    }

    pub(super) async fn create_user(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &Value,
    ) -> Result<Value, Refusal> {
        let request = parse_route(&routes::USER_CREATE, payload)?;
        let user = create_identity(self.identity, &request.email, &request.display_name).await?;
        let mut writer = self.writer.lock().await?;
        self.write_user_membership(
            &mut writer,
            attachment,
            caller,
            &user.principal_id,
            &MemberGrants::default(),
        )
        .await?;
        Ok(routes::USER_CREATE
            .answer(UserCreateResult {
                principal_id: user.principal_id.to_string(),
                enrolled: user.enrolled,
            })
            .map_err(anyhow::Error::from)?)
    }

    pub(super) async fn disable_user(&self, payload: &Value) -> Result<Value, Refusal> {
        let request = parse_route(&routes::USER_DISABLE, payload)?;
        let principal = parse_principal(&request.principal_id)?;
        let field = json!("principal_id");
        let error = match self.identity.disable(&principal).await? {
            DisableOutcome::Disabled => {
                return Ok(routes::USER_DISABLE
                    .answer(UserActivateResult {
                        principal_id: principal.to_string(),
                        status: "disabled".into(),
                    })
                    .map_err(anyhow::Error::from)?);
            }
            DisableOutcome::UserNotFound => DeclaredRefusal::UserNotFound { field },
            DisableOutcome::UserInAnotherOrg => DeclaredRefusal::UserInAnotherOrg { field },
        };
        Err(error.into())
    }

    async fn write_user_membership(
        &self,
        writer: &mut PgConnection,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        user: &PrincipalId,
        grants: &MemberGrants,
    ) -> Result<(), Refusal> {
        let mut transaction = self.begin(writer, attachment, caller).await?;
        invite_member(&mut transaction, user, self.org, grants)
            .await
            .map_err(|error| {
                if error.refusal() == Some(IdentityRefusal::UserInAnotherOrg) {
                    Refusal::from(DeclaredRefusal::UserInAnotherOrg {
                        field: json!("email"),
                    })
                } else {
                    identity_refusal(error)
                }
            })?;
        // Activation holds the principal lock. Refuse if disable won the race
        // between identity's successful response and this membership write.
        let active = crate::control_sql::principal_active(&mut transaction, user)
            .await
            .map_err(anyhow::Error::from)?;
        if !active {
            return Err(user_refused());
        }
        transaction.commit().await.map_err(anyhow::Error::from)?;
        Ok(())
    }

    /// Identity creates or reuses the user, one transaction writes the org
    /// membership and the grants, and identity mails the invitation only when
    /// the user has no password.
    pub(super) async fn invite(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &Value,
    ) -> Result<Value, Refusal> {
        let request = parse_route(&routes::USER_INVITE, payload)?;
        let identity = self.identity;
        let user = create_identity(identity, &request.email, &request.display_name).await?;
        let grants = MemberGrants {
            org_admin: request.org_admin,
            project_admins: request.project_admins,
            memberships: request
                .memberships
                .into_iter()
                .map(|membership| (membership.project, membership.env))
                .collect(),
        };
        let mut writer = self.writer.lock().await?;
        self.write_user_membership(&mut writer, attachment, caller, &user.principal_id, &grants)
            .await?;
        drop(writer);
        let mut project_envs: std::collections::BTreeSet<(
            wamn_registry::ProjectId,
            wamn_registry::EnvName,
        )> = grants.memberships.into_iter().collect();
        let admin_targets: Vec<Option<&wamn_registry::ProjectId>> = if grants.org_admin {
            vec![None]
        } else {
            grants.project_admins.iter().map(Some).collect()
        };
        for project in admin_targets {
            project_envs.extend(self.project_envs(caller, project).await?);
        }
        let project_envs: Vec<_> = project_envs.into_iter().collect();
        self.write_apps(attachment, caller, &user.principal_id, &project_envs)
            .await?;
        if !user.enrolled {
            identity.invite(&user.principal_id).await?;
        }
        Ok(routes::USER_INVITE
            .answer(UserInviteResult {
                principal_id: user.principal_id.to_string(),
                enrolled: user.enrolled,
                invited: !user.enrolled,
            })
            .map_err(anyhow::Error::from)?)
    }
}

pub(super) fn user_result(row: OrgUser) -> UserListResultUser {
    UserListResultUser {
        principal_id: row.principal_id.to_string(),
        email: row.email,
        display_name: row.display_name,
        status: row.status,
        principal_status: row.principal_status,
        org_admin: row.org_admin,
    }
}

async fn create_identity(
    identity: &UserClient,
    email: &str,
    display_name: &str,
) -> Result<UserResponse, Refusal> {
    require_user_contact(email, display_name).map_err(identity_refusal)?;
    identity.create(email, display_name).await.map_err(|error| {
        if error.is::<UserRefused>() {
            user_refused()
        } else {
            Refusal::Failed(error)
        }
    })
}

fn user_refused() -> Refusal {
    Refusal::from(DeclaredRefusal::UserRefused {
        field: json!("email"),
    })
}

/// Grant the first owner under the provisioning actor and invite them until enrolled.
pub(crate) async fn first_owner(
    handlers: &crate::host_route::HostRouteHandlers,
    email: &str,
) -> anyhow::Result<hyper::StatusCode> {
    use hyper::StatusCode;
    use wamn_authentication::administration::{AppTarget, read_project_authority};
    use wamn_identity::control_admission::ORG_ADMIN_ROLE;
    use wamn_identity::identity::org::lock_membership;
    use wamn_identity_protocol::PlatformComponent;

    let display_name = email.trim().split('@').next().unwrap_or_default();
    let display_name = &display_name[..display_name.floor_char_boundary(200)];
    if require_user_contact(email, display_name).is_err() {
        return Ok(StatusCode::BAD_REQUEST);
    }

    let identity = &handlers.identity;
    let user = match create_identity(identity, email, display_name).await {
        Ok(user) => user,
        Err(Refusal::Declared(_)) => return Ok(StatusCode::BAD_REQUEST),
        Err(Refusal::Failed(error)) => return Err(error),
        Err(Refusal::Delivery(_)) => unreachable!("identity creation does not route requests"),
    };
    let org = &handlers.org;
    let mut writer = handlers.writer.lock().await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut writer).await?;
    let registered = crate::control_sql::login_matches_org(&mut tx, org).await?;
    if !registered {
        return Ok(StatusCode::FORBIDDEN);
    }
    crate::control_sql::lock_first_owner(&mut tx, org).await?;
    let (has_owner, same_owner) = crate::control_sql::org_role_holders(
        &mut tx,
        org,
        ORG_ADMIN_ROLE,
        &email.trim().to_lowercase(),
    )
    .await?;
    if has_owner && !same_owner {
        return Ok(StatusCode::CONFLICT);
    }

    if !has_owner {
        let grants = MemberGrants {
            org_admin: true,
            ..MemberGrants::default()
        };
        if let Err(error) = invite_member(&mut tx, &user.principal_id, org, &grants).await {
            if error.refusal() == Some(IdentityRefusal::UserInAnotherOrg) {
                return Ok(StatusCode::CONFLICT);
            }
            return Err(error.into());
        }
        let active = crate::control_sql::principal_active(&mut tx, &user.principal_id).await?;
        if !active {
            return Ok(StatusCode::BAD_REQUEST);
        }
    }
    tx.commit().await?;
    drop(writer);

    let deployments =
        crate::control_sql::configured_project_deployments(&handlers.control, org).await?;
    let provisioner = PlatformComponent::Provisioning;
    let actor = provisioner.principal_id();
    let operation = provisioner.principal_name();
    for (triple, instance) in deployments {
        let login = handlers.logins.login(&triple, &instance).await?;
        let authority = {
            let mut connection = handlers.control.acquire().await?;
            let mut system =
                wamn_postgres::provisioning_transaction::provisioning_transaction(&mut connection)
                    .await?;
            lock_membership(&mut system, &user.principal_id, org).await?;
            let authority = read_project_authority(
                &mut system,
                AppTarget {
                    org,
                    project: &triple.project,
                    env: &triple.env,
                },
                &user.principal_id,
            )
            .await?;
            system.commit().await?;
            authority
        };
        super::write_app(
            login.into(),
            &operation,
            &actor,
            &user.principal_id,
            &handlers.issuer,
            &authority,
        )
        .await?;
    }
    if !user.enrolled {
        identity.invite(&user.principal_id).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}
