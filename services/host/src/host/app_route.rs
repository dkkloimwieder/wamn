//! The application administration routes of every application audience
//! (docs/architecture/execution.md#host-run-routes).
//!
//! Administration requires `admin`, which the router tests before the handler
//! runs. Counter writes require their operation grant. A route runs in one host-owned transaction under
//! the environment's `wamn_platform` login, which binds `app.user_id`
//! to the caller and `app.operation` to the route's sealed operation id. A
//! role or permission write first takes the project lock that `wamn` and
//! release reconciliation take. The writes are the functions of
//! `wamn_authentication::administration`, which `wamn` also calls, so no
//! second writer exists. A grant stores one row, and a caller holds exactly
//! its rows, so a grant works while two releases serve during a rollout.
//!
use std::collections::{BTreeMap, BTreeSet};
use wamn_identity_protocol::ADMIN_ROLE;
use wamn_identity_protocol::PrincipalId;
use wamn_package::sealed_operation_reference;
use wamn_postgres::operation_grant_lock::lock_operation_grants;
use wamn_routes::HostAttachment;
use wamn_routes::HostOperation;
use wamn_routes::HostRouteAuthority;
use wamn_routes::host_operations as routes;
use wamn_routes::host_wire::{
    AppUserListResult, AppUserListResultUser, DeclaredRefusal, NumberCounterSetRequest,
    NumberCounterSetResult, PermissionGrantResult, PermissionListResult,
    PermissionListResultOperation, PermissionRevokeResult, RoleActivateResult, RoleCreateResult,
    RoleDeactivateResult, RoleListResult, UserRoleGrantResult, UserRoleRevokeResult,
};

use serde_json::Value;
use sqlx::PgConnection as Client;
use wamn_app::app_config::AppConfig;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{Refusal, parse_route};
use wamn_authentication::administration::{
    AdministrationError, AdministrationRefusal, GrantAuthority, GrantChange, activate_role,
    app_users, create_role, deactivate_role, mutate_grant, permission_is_grantable,
    permission_rows, role_names,
};
use wamn_plugin::OperationHost;
use wamn_plugin::number_counter::{CounterSet, CounterSetRefusal};
use wamn_plugin::operation_sql::administration_transaction;

/// What the application routes of one host use.
pub(crate) struct AppRoutes<'a> {
    pub(crate) postgres: &'a OperationHost,
    pub(crate) pools: &'a wamn_postgres::WamnPostgres,
    pub(crate) project: &'a wamn_registry::ProjectId,
    pub(crate) config: &'a AppConfig,
    pub(crate) project_env_key: &'a wamn_registry::ProjectEnvKey,
}

fn administration_refusal(error: AdministrationError) -> Refusal {
    match error {
        AdministrationError::Refused(refusal) => declared(&refusal),
        AdministrationError::Failed(error) => Refusal::Failed(error.into()),
    }
}

/// The code and detail that the contract of the route declares for one
/// refusal. `field` names the input member the refusal is about.
fn declared(refusal: &AdministrationRefusal) -> Refusal {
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

/// The code and detail that the contract of `number_counter.set` declares
/// for one refused set.
fn counter_set_refusal(refusal: &CounterSetRefusal) -> Refusal {
    let refusal = match refusal {
        CounterSetRefusal::InvalidInput { field } => DeclaredRefusal::InvalidInput {
            field: (*field).into(),
            message: None,
        },
        CounterSetRefusal::RequestIdContainsNul => {
            let field = "request_id";
            DeclaredRefusal::InvalidInput {
                field: field.into(),
                message: Some(format!("{field} must not contain a NUL character")),
            }
        }
        CounterSetRefusal::SequenceNotFound => DeclaredRefusal::SequenceNotFound {
            field: "sequence".into(),
        },
        CounterSetRefusal::CounterNotFound => DeclaredRefusal::CounterNotFound {
            field: "counter".into(),
        },
        CounterSetRefusal::AssignedPerKey => DeclaredRefusal::CounterAssignedPerKey {
            field: "counter".into(),
        },
        CounterSetRefusal::IdempotencyConflict => DeclaredRefusal::IdempotencyConflict {
            field: "request_id".into(),
        },
    };
    refusal.into()
}

impl AppRoutes<'_> {
    /// Serve one application route. `request_id` is the request id of a
    /// write, which `number_counter.set` logs in the write log.
    pub(crate) async fn handle(
        &self,
        attachment: &HostAttachment,
        caller: AuthenticatedCaller,
        request_id: Option<&str>,
        payload: &Value,
    ) -> Result<Value, Refusal> {
        if attachment.route.operation == HostOperation::NumberCounterSet {
            let request = parse_route(&routes::NUMBER_COUNTER_SET, payload)?;
            return self
                .set_counter(attachment, caller, request_id, request)
                .await;
        }
        let project_env_key = self.project_env_key;
        self.serve(attachment, caller.principal_id(), payload, project_env_key)
            .await
    }

    async fn serve(
        &self,
        attachment: &HostAttachment,
        principal: &PrincipalId,
        payload: &Value,
        project_env_key: &wamn_registry::ProjectEnvKey,
    ) -> Result<Value, Refusal> {
        match attachment.route.operation {
            HostOperation::AppUserList => {
                parse_route(&routes::APP_USER_LIST, payload)?;
                self.run(attachment, principal, false, async |client| {
                    let mut listed = Vec::new();
                    for user in app_users(client).await.map_err(administration_refusal)? {
                        let admin_covered = user.roles.iter().any(|role| role == ADMIN_ROLE);
                        listed.push(AppUserListResultUser {
                            id: user.id.to_string(),
                            email: user.email,
                            display_name: user.display_name,
                            roles: user.roles,
                            admin_covered,
                        });
                    }
                    Ok(routes::APP_USER_LIST
                        .answer(AppUserListResult { users: listed })
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::RoleList => {
                parse_route(&routes::ROLE_LIST, payload)?;
                self.run(attachment, principal, false, async |client| {
                    Ok(routes::ROLE_LIST
                        .answer(RoleListResult {
                            roles: role_names(client).await.map_err(administration_refusal)?,
                        })
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::RoleCreate => {
                let request = parse_route(&routes::ROLE_CREATE, payload)?;
                self.run(attachment, principal, true, async |client| {
                    let created = create_role(client, &request.role)
                        .await
                        .map_err(administration_refusal)?;
                    Ok(routes::ROLE_CREATE
                        .answer(RoleCreateResult { created })
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::RoleDeactivate => {
                let request = parse_route(&routes::ROLE_DEACTIVATE, payload)?;
                self.run(attachment, principal, true, async |client| {
                    let deactivated = deactivate_role(client, &request.role)
                        .await
                        .map_err(administration_refusal)?;
                    Ok(routes::ROLE_DEACTIVATE
                        .answer(RoleDeactivateResult { deactivated })
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::RoleActivate => {
                let request = parse_route(&routes::ROLE_ACTIVATE, payload)?;
                self.run(attachment, principal, true, async |client| {
                    let activated = activate_role(client, &request.role)
                        .await
                        .map_err(administration_refusal)?;
                    Ok(routes::ROLE_ACTIVATE
                        .answer(RoleActivateResult { activated })
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::PermissionList => {
                let request = parse_route(&routes::PERMISSION_LIST, payload)?;
                self.run(attachment, principal, false, async |client| {
                    let rows = if request.role == ADMIN_ROLE {
                        Vec::new()
                    } else {
                        permission_rows(client, &request.role)
                            .await
                            .map_err(administration_refusal)?
                    };
                    let workflows = super::workflow::lifecycle::permissions(client, self.config)
                        .await
                        .map_err(anyhow::Error::from)?;
                    Ok(routes::PERMISSION_LIST
                        .answer(self.permission_list(&request.role, &rows, &workflows))
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::PermissionGrant => {
                let request = parse_route(&routes::PERMISSION_GRANT, payload)?;
                self.run(attachment, principal, true, async |client| {
                    let outcome = mutate_grant(
                        client,
                        project_env_key,
                        GrantAuthority::User(principal),
                        GrantChange::Permission {
                            role: &request.role,
                            reference: request.operation.as_str(),
                            grant: true,
                        },
                    )
                    .await
                    .map_err(|error| administration_refusal(error.into()))?;
                    Ok(routes::PERMISSION_GRANT
                        .answer(PermissionGrantResult {
                            rows_added: outcome.rows_added,
                        })
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::PermissionRevoke => {
                let request = parse_route(&routes::PERMISSION_REVOKE, payload)?;
                self.run(attachment, principal, true, async |client| {
                    mutate_grant(
                        client,
                        project_env_key,
                        GrantAuthority::User(principal),
                        GrantChange::Permission {
                            role: &request.role,
                            reference: request.operation.as_str(),
                            grant: false,
                        },
                    )
                    .await
                    .map_err(|error| administration_refusal(error.into()))?;
                    Ok(routes::PERMISSION_REVOKE
                        .answer(PermissionRevokeResult {})
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::UserRoleGrant => {
                let request = parse_route(&routes::USER_ROLE_GRANT, payload)?;
                self.run(attachment, principal, true, async |client| {
                    let granted = mutate_grant(
                        client,
                        project_env_key,
                        GrantAuthority::User(principal),
                        GrantChange::UserRole {
                            user_id: &request.user_id,
                            role: &request.role,
                            grant: true,
                        },
                    )
                    .await
                    .map_err(|error| administration_refusal(error.into()))?;
                    Ok(routes::USER_ROLE_GRANT
                        .answer(UserRoleGrantResult {
                            granted: granted.changed,
                        })
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::UserRoleRevoke => {
                let request = parse_route(&routes::USER_ROLE_REVOKE, payload)?;
                self.run(attachment, principal, true, async |client| {
                    let revoked = mutate_grant(
                        client,
                        project_env_key,
                        GrantAuthority::User(principal),
                        GrantChange::UserRole {
                            user_id: &request.user_id,
                            role: &request.role,
                            grant: false,
                        },
                    )
                    .await
                    .map_err(|error| administration_refusal(error.into()))?;
                    Ok(routes::USER_ROLE_REVOKE
                        .answer(UserRoleRevokeResult {
                            revoked: revoked.changed,
                        })
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            handler => Err(Refusal::Failed(anyhow::anyhow!(
                "the application routes do not serve the host handler {handler:?}"
            ))),
        }
    }

    /// Set one counter of a sequence of the requested application in an
    /// operation transaction of the guest authority, logged in the write log
    /// under the route's operation and the request id
    /// (docs/architecture/data-access.md#setting-a-counter). The application is
    /// a declared application of the release.
    async fn set_counter(
        &self,
        attachment: &HostAttachment,
        caller: AuthenticatedCaller,
        request_id: Option<&str>,
        request: NumberCounterSetRequest,
    ) -> Result<Value, Refusal> {
        require_counter_app(&self.config.app, &request.app)
            .map_err(|refusal| counter_set_refusal(&refusal))?;
        let set = CounterSet {
            app: request.app,
            sequence: request.sequence,
            counter: request.counter,
            key: request.key,
            value: request.value,
        };
        let value = wamn_plugin::number_counter::set_number_counter(
            self.postgres,
            self.project,
            self.project_env_key,
            caller,
            &attachment.operation,
            request_id.unwrap_or_default(),
            &set,
        )
        .await
        .map_err(|error| match error.refusal() {
            Some(refusal) => counter_set_refusal(refusal),
            None => Refusal::Failed(error.into()),
        })?;
        Ok(routes::NUMBER_COUNTER_SET
            .answer(NumberCounterSetResult { value })
            .map_err(anyhow::Error::from)?)
    }

    /// Run `work` in one administration transaction of the route. A role or
    /// permission write first takes the project lock.
    async fn run(
        &self,
        attachment: &HostAttachment,
        principal: &PrincipalId,
        lock: bool,
        work: impl AsyncFnOnce(&mut Client) -> Result<Value, Refusal>,
    ) -> Result<Value, Refusal> {
        let project_env_key = self.project_env_key;
        administration_transaction(
            self.pools,
            self.project,
            principal,
            &attachment.operation.clone().into(),
            async |client| {
                if lock {
                    lock_operation_grants(client, project_env_key)
                        .await
                        .map_err(anyhow::Error::from)?;
                }
                work(client).await
            },
        )
        .await?
    }

    /// List the operations that the release serves and the role's stored permissions.
    /// Show which permissions the role holds and which operations a grant can name.
    fn permission_list(
        &self,
        role: &str,
        rows: &[String],
        workflows: &[String],
    ) -> PermissionListResult {
        let served: BTreeSet<&str> = self
            .config
            .components
            .iter()
            .flat_map(|component| &component.operations)
            .filter(|(_, operation)| operation.public)
            .map(|(operation, _)| sealed_operation_reference(operation.as_str()))
            .chain(workflows.iter().map(String::as_str))
            .collect();
        let host: BTreeMap<String, HostRouteAuthority> = wamn_routes::HostRouteSet::App
            .attachments()
            .map(|(_, attachment)| (attachment.reference.clone(), attachment.route.authority))
            .collect();
        let mut operations = served.clone();
        operations.extend(host.keys().map(String::as_str));
        operations.extend(rows.iter().map(String::as_str));
        let operations = operations
            .into_iter()
            .map(|operation| {
                let authority = host.get(operation);
                PermissionListResultOperation {
                    operation: operation.to_owned(),
                    served: served.contains(operation) || authority.is_some(),
                    grantable: permission_is_grantable(operation),
                    admin_only: authority == Some(&HostRouteAuthority::Admin),
                    selected: rows.iter().any(|row| row == operation),
                }
            })
            .collect();
        PermissionListResult {
            role: role.to_owned(),
            admin: role == ADMIN_ROLE,
            operations,
        }
    }
}

fn require_counter_app(
    served: &wamn_registry::AppName,
    app: &wamn_registry::AppName,
) -> Result<(), CounterSetRefusal> {
    if served == app {
        Ok(())
    } else {
        Err(CounterSetRefusal::InvalidInput { field: "app" })
    }
}

#[cfg(test)]
mod tests {
    use super::{CounterSetRefusal, DeclaredRefusal, Refusal, counter_set_refusal};

    #[test]
    fn counter_set_request_id_nul_message() {
        let refusal = counter_set_refusal(&CounterSetRefusal::RequestIdContainsNul);
        let Refusal::Declared(refusal) = refusal else {
            panic!("expected a declared counter set refusal: {refusal:?}");
        };
        let DeclaredRefusal::InvalidInput { message, .. } = *refusal else {
            panic!("expected an invalid input refusal: {refusal:?}");
        };
        assert_eq!(
            message.as_deref(),
            Some("request_id must not contain a NUL character"),
        );
    }
}
