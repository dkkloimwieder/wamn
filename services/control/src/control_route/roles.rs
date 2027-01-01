//! Project role administration after system database authorization.
use super::{Admission, ControlRoutes, EnvTarget, Refusal};
use serde_json::Value;
use sqlx::{Connection as _, PgConnection};
use wamn_app::app_config::AppConfig;
use wamn_app::native_routes::{DeliveryError, parse, parse_route};
use wamn_authentication::administration::{
    AdministrationError, AdministrationRefusal, GrantAuthority, GrantChange, activate_role,
    app_users, create_role, deactivate_role, mutate_grant, permission_rows, roles,
};
use wamn_identity_protocol::{ADMIN_ROLE, PrincipalId};
use wamn_registry::{OrgId, ProjectEnvKey};
use wamn_routes::host_wire::{
    DeclaredRefusal, PermissionGrantResult, PermissionRevokeResult, RoleActivateResult,
    RoleCreateResult, RoleDeactivateResult, RoleListResult, RoleListResultRole,
    UserRoleGrantResult, UserRoleListResult, UserRoleListResultUser, UserRoleRevokeResult,
};
use wamn_routes::{HostAttachment, HostOperation, host_operations as routes};

mod operations;

impl ControlRoutes<'_> {
    pub(super) async fn role_administration(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        payload: &Value,
    ) -> Result<Value, Refusal> {
        let target: EnvTarget = parse(payload)?;
        let (login, apps) = self.role_access(attachment, caller, &target).await?;
        let mut client = wamn_postgres::connect(login).await?;
        execute(
            &mut client,
            attachment,
            caller,
            self.org,
            &target,
            payload,
            &apps,
        )
        .await
    }

    pub(crate) async fn role_access(
        &self,
        attachment: &HostAttachment,
        caller: &PrincipalId,
        target: &EnvTarget,
    ) -> Result<(wamn_postgres::ConnectionInput<'static>, Vec<AppConfig>), Refusal> {
        let mut writer = self.writer.lock().await?;
        self.begin_in(
            &mut writer,
            attachment,
            caller,
            Admission::Envs(&target.project, &target.env, None),
        )
        .await?
        .commit()
        .await
        .map_err(anyhow::Error::from)?;
        drop(writer);
        let apps = if attachment.route.operation == HostOperation::PermissionList {
            let namespace = self.logins.namespace(&target.env).await?;
            operations::read(
                &self.execution.handlers.kubernetes,
                &namespace,
                self.org,
                target,
            )
            .await?
        } else {
            Vec::new()
        };
        let login = self.login(&target.project, &target.env).await?;
        Ok((login, apps))
    }
}

/// Run the authorized operation with the environment's platform connection.
pub(crate) async fn execute(
    client: &mut PgConnection,
    attachment: &HostAttachment,
    caller: &PrincipalId,
    org: &OrgId,
    target: &EnvTarget,
    payload: &Value,
    apps: &[AppConfig],
) -> Result<Value, Refusal> {
    let key = wamn_registry::project_env_key(org, &target.project, &target.env);
    let mut tx = client.begin().await.map_err(anyhow::Error::from)?;
    wamn_postgres::bind_transaction_identity(
        &mut tx,
        caller,
        "",
        "",
        Some(attachment.operation.as_str()),
        None,
    )
    .await
    .map_err(anyhow::Error::from)?;
    if attachment.method() == "POST" {
        wamn_postgres::operation_grant_lock::lock_operation_grants(&mut tx, &key)
            .await
            .map_err(anyhow::Error::from)?;
    }
    let result = apply(
        &mut tx,
        attachment.route.operation,
        caller,
        &key,
        payload,
        apps,
    )
    .await?;
    tx.commit().await.map_err(anyhow::Error::from)?;
    Ok(result)
}

async fn apply(
    client: &mut PgConnection,
    operation: HostOperation,
    caller: &PrincipalId,
    key: &ProjectEnvKey,
    payload: &Value,
    apps: &[AppConfig],
) -> Result<Value, Refusal> {
    let result = match operation {
        HostOperation::UserRoleList => {
            parse_route(&routes::USER_ROLE_LIST, payload)?;
            let users = app_users(client)
                .await
                .map_err(administration_refusal)?
                .into_iter()
                .map(|user| UserRoleListResultUser {
                    id: user.id.to_string(),
                    r#type: user.r#type,
                    email: user.email,
                    display_name: user.display_name,
                    admin_covered: user.roles.iter().any(|role| role == ADMIN_ROLE),
                    roles: user.roles,
                })
                .collect();
            routes::USER_ROLE_LIST.answer(UserRoleListResult { users })
        }
        HostOperation::RoleList => {
            parse_route(&routes::ROLE_LIST, payload)?;
            let roles = roles(client)
                .await
                .map_err(administration_refusal)?
                .into_iter()
                .map(|(name, active)| RoleListResultRole {
                    admin: name == ADMIN_ROLE,
                    name,
                    active,
                })
                .collect();
            routes::ROLE_LIST.answer(RoleListResult { roles })
        }
        HostOperation::RoleCreate => {
            let request = parse_route(&routes::ROLE_CREATE, payload)?;
            let created = create_role(client, &request.role)
                .await
                .map_err(administration_refusal)?;
            routes::ROLE_CREATE.answer(RoleCreateResult { created })
        }
        HostOperation::RoleActivate => {
            let request = parse_route(&routes::ROLE_ACTIVATE, payload)?;
            let activated = activate_role(client, &request.role)
                .await
                .map_err(administration_refusal)?;
            routes::ROLE_ACTIVATE.answer(RoleActivateResult { activated })
        }
        HostOperation::RoleDeactivate => {
            let request = parse_route(&routes::ROLE_DEACTIVATE, payload)?;
            let deactivated = deactivate_role(client, &request.role)
                .await
                .map_err(administration_refusal)?;
            routes::ROLE_DEACTIVATE.answer(RoleDeactivateResult { deactivated })
        }
        HostOperation::PermissionList => {
            let request = parse_route(&routes::PERMISSION_LIST, payload)?;
            let rows = if request.role == ADMIN_ROLE {
                Vec::new()
            } else {
                permission_rows(client, &request.role)
                    .await
                    .map_err(administration_refusal)?
            };
            let workflows = sqlx::query_as(
                "SELECT app, workflow_id FROM catalog.workflow
                 WHERE env = $1 AND enabled AND trigger = 'request'",
            )
            .bind(request.env.as_str())
            .fetch_all(client)
            .await
            .map_err(anyhow::Error::from)?;
            routes::PERMISSION_LIST.answer(operations::list(apps, request.role, rows, workflows)?)
        }
        HostOperation::PermissionGrant | HostOperation::PermissionRevoke => {
            let grant = operation == HostOperation::PermissionGrant;
            let request = if grant {
                parse_route(&routes::PERMISSION_GRANT, payload)?
            } else {
                parse_route(&routes::PERMISSION_REVOKE, payload)?
            };
            let outcome = mutate_grant(
                client,
                key,
                GrantAuthority::User(caller),
                GrantChange::Permission {
                    role: &request.role,
                    reference: request.operation.as_str(),
                    grant,
                },
            )
            .await
            .map_err(|error| administration_refusal(error.into()))?;
            if grant {
                routes::PERMISSION_GRANT.answer(PermissionGrantResult {
                    rows_added: outcome.rows_added,
                })
            } else {
                routes::PERMISSION_REVOKE.answer(PermissionRevokeResult {})
            }
        }
        HostOperation::UserRoleGrant | HostOperation::UserRoleRevoke => {
            let grant = operation == HostOperation::UserRoleGrant;
            let request = if grant {
                parse_route(&routes::USER_ROLE_GRANT, payload)?
            } else {
                parse_route(&routes::USER_ROLE_REVOKE, payload)?
            };
            let outcome = mutate_grant(
                client,
                key,
                GrantAuthority::User(caller),
                GrantChange::UserRole {
                    role: &request.role,
                    user_id: &request.user_id,
                    grant,
                },
            )
            .await
            .map_err(|error| administration_refusal(error.into()))?;
            if grant {
                routes::USER_ROLE_GRANT.answer(UserRoleGrantResult {
                    granted: outcome.changed,
                })
            } else {
                routes::USER_ROLE_REVOKE.answer(UserRoleRevokeResult {
                    revoked: outcome.changed,
                })
            }
        }
        _ => {
            return Err(Refusal::Failed(anyhow::anyhow!(
                "unexpected role operation {operation:?}"
            )));
        }
    };
    Ok(result.map_err(anyhow::Error::from)?)
}

fn administration_refusal(error: AdministrationError) -> Refusal {
    match error {
        AdministrationError::Refused(refusal) => role_refusal(&refusal),
        AdministrationError::Failed(error) => Refusal::Failed(error.into()),
    }
}

fn role_refusal(refusal: &AdministrationRefusal) -> Refusal {
    let refusal = match refusal {
        AdministrationRefusal::AdminTakesNoPermission
        | AdministrationRefusal::AdminCreated
        | AdministrationRefusal::AdminStatusFixed => DeclaredRefusal::AdminFixed {
            field: "role".into(),
        },
        AdministrationRefusal::NotProjectRole { .. } => DeclaredRefusal::InvalidInput {
            field: "role".into(),
            message: None,
        },
        AdministrationRefusal::RoleNotFound { .. } => DeclaredRefusal::RoleNotFound {
            field: "role".into(),
        },
        AdministrationRefusal::InvalidOperation => {
            return Refusal::Delivery(DeliveryError::InvalidPayload("/operation".into()));
        }
        AdministrationRefusal::NotGrantable { .. } => DeclaredRefusal::OperationNotGrantable {
            field: "operation".into(),
        },
        AdministrationRefusal::NotHeld { .. } => DeclaredRefusal::PermissionNotHeld {
            field: "operation".into(),
        },
        AdministrationRefusal::UserNotFound { .. } => DeclaredRefusal::UserNotFound {
            field: "user_id".into(),
        },
        AdministrationRefusal::AdminCovered { .. } => DeclaredRefusal::AdminCovered {
            field: "user_id".into(),
        },
    };
    refusal.into()
}
