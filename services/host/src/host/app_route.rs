//! The application administration routes of every application audience
//! (docs/architecture/execution.md#host-run-routes).
//!
//! The router tests each route's authority before its handler runs.
//! Numbering writes require their operation grant and use the guest SQL
//! login. Administration uses the environment's `wamn_platform` login. Each
//! route runs in one host-owned transaction, which binds `app.user_id`
//! to the caller and `app.operation` to the route's sealed operation id. A
//! role or permission write first takes the project lock that `wamn` and
//! release reconciliation take. The writes are the functions of
//! `wamn_authentication::administration`, which `wamn` also calls, so no
//! second writer exists. A grant stores one row, and a caller holds exactly
//! its rows, so a grant works while two releases serve during a rollout.
//!
use std::collections::{BTreeMap, BTreeSet};
use wamn_identity_protocol::ADMIN_ROLE;
use wamn_postgres::operation_grant_lock::lock_operation_grants;
use wamn_routes::HostAttachment;
use wamn_routes::HostOperation;
use wamn_routes::HostRouteAuthority;
use wamn_routes::host_operations as routes;
use wamn_routes::host_wire::{
    AppUserListResult, AppUserListResultUser, AppUserLookupResult, DeclaredRefusal,
    FileLookupResult, PermissionGrantResult, PermissionListResult, PermissionListResultOperation,
    PermissionRevokeResult, RoleActivateResult, RoleCreateResult, RoleDeactivateResult,
    RoleListResult, UserRoleGrantResult, UserRoleRevokeResult,
};

use serde_json::Value;
use sqlx::PgConnection as Client;
use wamn_app::app_config::AppConfig;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_app::native_routes::{Refusal, parse_route};
use wamn_authentication::administration::{
    AdministrationError, AdministrationRefusal, GrantAuthority, GrantChange, activate_role,
    app_users, create_role, deactivate_role, mutate_grant, permission_is_grantable,
    permission_rows, role_names, user_lookup,
};
use wamn_plugin::OperationHost;
use wamn_plugin::number_counter::{NumberSet, NumberSetRefusal};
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

/// The code and detail that the numbering routes declare for a refused set.
fn number_set_refusal(refusal: &NumberSetRefusal) -> Refusal {
    let refusal = match refusal {
        NumberSetRefusal::InvalidInput { field } => DeclaredRefusal::InvalidInput {
            field: (*field).into(),
            message: None,
        },
        NumberSetRefusal::RequestIdContainsNul => {
            let field = "request_id";
            DeclaredRefusal::InvalidInput {
                field: field.into(),
                message: Some(format!("{field} must not contain a NUL character")),
            }
        }
        NumberSetRefusal::SequenceNotFound => DeclaredRefusal::SequenceNotFound {
            field: "sequence".into(),
        },
        NumberSetRefusal::CounterNotFound => DeclaredRefusal::CounterNotFound {
            field: "counter".into(),
        },
        NumberSetRefusal::AssignedPerKey => DeclaredRefusal::CounterAssignedPerKey {
            field: "counter".into(),
        },
        NumberSetRefusal::PatternCounterChanged => DeclaredRefusal::PatternCounterChanged {
            field: "pattern".into(),
        },
        NumberSetRefusal::PatternFieldsAdded => DeclaredRefusal::PatternFieldsAdded {
            field: "pattern".into(),
        },
        NumberSetRefusal::PatternRequiresBareCounter => DeclaredRefusal::PatternRequiresBareCounter {
            field: "pattern".into(),
        },
        NumberSetRefusal::IdempotencyConflict => DeclaredRefusal::IdempotencyConflict {
            field: "request_id".into(),
        },
        NumberSetRefusal::PermissionDenied { operation } => DeclaredRefusal::PermissionDenied {
            operation: operation.as_str().into(),
        },
    };
    refusal.into()
}

impl AppRoutes<'_> {
    /// Serve one application route. `request_id` is the request id of a
    /// numbering change, which the numbering routes record in the write log.
    pub(crate) async fn handle(
        &self,
        attachment: &HostAttachment,
        caller: AuthenticatedCaller,
        request_id: Option<&str>,
        payload: &Value,
    ) -> Result<Value, Refusal> {
        match attachment.route.operation {
            HostOperation::NumberCounterSet => {
                let request = parse_route(&routes::NUMBER_COUNTER_SET, payload)?;
                require_counter_app(&self.config.app, &request.app)?;
                self.set_number(attachment, caller, request_id, NumberSet::Counter(&request))
                    .await
            }
            HostOperation::NumberSequenceSet => {
                let request = parse_route(&routes::NUMBER_SEQUENCE_SET, payload)?;
                require_counter_app(&self.config.app, &request.app)?;
                self.set_number(attachment, caller, request_id, NumberSet::Pattern(&request))
                    .await
            }
            _ => {
                self.serve(attachment, &caller, payload, self.project_env_key)
                    .await
            }
        }
    }

    async fn serve(
        &self,
        attachment: &HostAttachment,
        caller: &AuthenticatedCaller,
        payload: &Value,
        project_env_key: &wamn_registry::ProjectEnvKey,
    ) -> Result<Value, Refusal> {
        match attachment.route.operation {
            HostOperation::AppUserLookup => {
                parse_route(&routes::APP_USER_LOOKUP, payload)?;
                self.run(attachment, caller, false, async |client| {
                    let users = user_lookup(client).await.map_err(anyhow::Error::from)?;
                    Ok(routes::APP_USER_LOOKUP
                        .answer(AppUserLookupResult { users })
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::FileLookup => {
                let request = parse_route(&routes::FILE_LOOKUP, payload)?;
                self.run(attachment, caller, false, async |client| {
                    let files = wamn_plugin::blobstore::lookup_metadata(
                        client,
                        &self.config.app,
                        &request.ids,
                    )
                    .await
                    .map_err(anyhow::Error::from)?;
                    Ok(routes::FILE_LOOKUP
                        .answer(FileLookupResult { files })
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::AppUserList => {
                parse_route(&routes::APP_USER_LIST, payload)?;
                self.run(attachment, caller, false, async |client| {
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
                self.run(attachment, caller, false, async |client| {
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
                self.run(attachment, caller, true, async |client| {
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
                self.run(attachment, caller, true, async |client| {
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
                self.run(attachment, caller, true, async |client| {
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
                self.run(attachment, caller, false, async |client| {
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
                        .answer(Self::permission_list(
                            self.config,
                            &request.role,
                            &rows,
                            &workflows,
                        ))
                        .map_err(anyhow::Error::from)?)
                })
                .await
            }
            HostOperation::PermissionGrant => {
                let request = parse_route(&routes::PERMISSION_GRANT, payload)?;
                self.run(attachment, caller, true, async |client| {
                    let outcome = mutate_grant(
                        client,
                        project_env_key,
                        GrantAuthority::User(caller.principal_id()),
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
                self.run(attachment, caller, true, async |client| {
                    mutate_grant(
                        client,
                        project_env_key,
                        GrantAuthority::User(caller.principal_id()),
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
                self.run(attachment, caller, true, async |client| {
                    let granted = mutate_grant(
                        client,
                        project_env_key,
                        GrantAuthority::User(caller.principal_id()),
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
                self.run(attachment, caller, true, async |client| {
                    let revoked = mutate_grant(
                        client,
                        project_env_key,
                        GrantAuthority::User(caller.principal_id()),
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

    async fn set_number(
        &self,
        attachment: &HostAttachment,
        caller: AuthenticatedCaller,
        request_id: Option<&str>,
        set: NumberSet<'_>,
    ) -> Result<Value, Refusal> {
        wamn_plugin::number_counter::set_number(
            self.postgres,
            self.project,
            self.project_env_key,
            caller,
            &attachment.operation,
            request_id.unwrap_or_default(),
            set,
        )
        .await
        .map_err(|error| match error.refusal() {
            Some(refusal) => number_set_refusal(refusal),
            None => Refusal::Failed(error.into()),
        })
    }

    /// Run `work` in one administration transaction of the route. A role or
    /// permission write first takes the project lock.
    async fn run(
        &self,
        attachment: &HostAttachment,
        caller: &AuthenticatedCaller,
        lock: bool,
        work: impl AsyncFnOnce(&mut Client) -> Result<Value, Refusal>,
    ) -> Result<Value, Refusal> {
        let project_env_key = self.project_env_key;
        administration_transaction(
            self.pools,
            self.project,
            caller,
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
        config: &AppConfig,
        role: &str,
        rows: &[String],
        workflows: &[String],
    ) -> PermissionListResult {
        let served: BTreeSet<&str> = config
            .public_references()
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
) -> Result<(), Refusal> {
    if served == app {
        Ok(())
    } else {
        Err(number_set_refusal(&NumberSetRefusal::InvalidInput { field: "app" }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    use wamn_app::ingress::CredentialType;
    use wamn_app::native_routes::{http_result, resolve_authorized_host_route, serve};
    use wamn_identity_protocol::{AuthorityClass, PrincipalId, workload_role::WorkloadRoleFamily};
    use wamn_package::canonical_name::CanonicalName;
    use wamn_postgres::{CredentialProvider, ResolvedCredential, WamnPostgres};
    use wamn_registry::{ProjectEnvKey, ProjectId};
    use wamn_routes::HostRouteSet;

    fn sequence_set_route() -> (&'static CanonicalName, &'static HostAttachment) {
        HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == HostOperation::NumberSequenceSet)
            .expect("the application serves the number sequence set route")
    }

    #[test]
    fn screen_topic_is_served_and_grantable() -> anyhow::Result<()> {
        let config = AppConfig {
            org: "acme".parse()?,
            project: "billing".parse()?,
            env: "dev".parse()?,
            app: "receiving".parse()?,
            grant_cache_seconds: 0,
            connections: Vec::new(),
            components: Vec::new(),
            screen_topics: BTreeMap::from([(
                "overlay:reading/live@1.0.0".parse()?,
                vec!["device.reading.*".parse()?],
            )]),
        };
        let list = AppRoutes::permission_list(&config, "reader", &[], &[]);
        assert!(
            list.operations
                .iter()
                .any(|op| op.operation == "overlay:reading/live" && op.served && op.grantable)
        );
        Ok(())
    }

    #[tokio::test]
    async fn file_lookup_reports_invalid_ids_and_unknown_fields() -> anyhow::Result<()> {
        let config = AppConfig {
            org: "acme".parse()?,
            project: "billing".parse()?,
            env: "dev".parse()?,
            app: "receiving".parse()?,
            grant_cache_seconds: 0,
            screen_topics: std::collections::BTreeMap::new(),
            connections: Vec::new(),
            components: Vec::new(),
        };
        let pools = Arc::new(WamnPostgres::with_provider(Arc::new(
            wamn_postgres::StaticCredentialProvider::default(),
        )));
        let authorization = Arc::new(wamn_authentication::authorization::Authorization::new(
            Arc::clone(&pools),
        ));
        let postgres = OperationHost::new(
            Arc::clone(&pools),
            authorization,
            wamn_engine::engine::MEMORY_CAP_BYTES as u64,
            Arc::new(wamn_blobstore::client::ObjectStorage::default()),
        );
        let project_env_key =
            wamn_registry::project_env_key(&config.org, &config.project, &config.env);
        let host = AppRoutes {
            postgres: &postgres,
            pools: &pools,
            project: &config.project,
            config: &config,
            project_env_key: &project_env_key,
        };
        let (id, attachment) = HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == HostOperation::FileLookup)
            .expect("file lookup attachment");
        let caller = AuthenticatedCaller::new(
            id.clone(),
            "00000000-0000-4000-8000-000000000081".parse()?,
            CredentialType::Session,
            false,
            std::collections::HashSet::new(),
            None,
        );
        for (value, expected_pointer) in [
            (json!({"ids": []}), "/ids"),
            (json!({"ids": ["invalid"]}), "/ids/0"),
            (json!({"ids": [uuid::Uuid::nil()], "extra": true}), "/extra"),
        ] {
            let error = host
                .serve(attachment, &caller, &value, &project_env_key)
                .await
                .unwrap_err();
            let Refusal::Delivery(wamn_app::native_routes::DeliveryError::InvalidPayload(pointer)) =
                error
            else {
                anyhow::bail!("expected a file lookup schema refusal");
            };
            assert_eq!(pointer, expected_pointer);
        }
        Ok(())
    }

    #[test]
    fn sequence_set_refuses_a_caller_without_its_grant() -> anyhow::Result<()> {
        let (id, attachment) = sequence_set_route();
        let caller = AuthenticatedCaller::new(
            id.clone(),
            "00000000-0000-4000-8000-000000000081".parse()?,
            CredentialType::Session,
            false,
            Default::default(),
            None,
        );
        let denial = resolve_authorized_host_route(HostRouteSet::App, id, Some(&caller))
            .expect("the route is registered")
            .expect_err("the caller lacks the number sequence set grant");
        let (status, body) = http_result(attachment, Err(denial));
        assert_eq!(status, 403);
        assert_eq!(body["error"]["code"], "permission-denied");
        assert_eq!(body["error"]["operation"], attachment.operation.as_str());
        Ok(())
    }

    #[test]
    fn pattern_validation_refusals_name_the_pattern() -> anyhow::Result<()> {
        for (refusal, code) in [
            (NumberSetRefusal::InvalidInput { field: "pattern" }, "invalid_input"),
            (NumberSetRefusal::PatternFieldsAdded, "pattern_fields_added"),
            (NumberSetRefusal::PatternRequiresBareCounter, "pattern_requires_bare_counter"),
        ] {
            let Refusal::Declared(refusal) = number_set_refusal(&refusal) else {
                panic!("expected a declared refusal for {code}");
            };
            let body = serde_json::to_value(refusal)?;
            assert_eq!(body["code"], code);
            assert_eq!(body["detail"]["field"], "pattern");
        }
        Ok(())
    }

    struct LocalGuestCredential(ResolvedCredential);

    #[async_trait::async_trait]
    impl CredentialProvider for LocalGuestCredential {
        async fn resolve(
            &self,
            _project: &ProjectId,
            class: AuthorityClass,
            _project_env_key: Option<&ProjectEnvKey>,
        ) -> anyhow::Result<Option<ResolvedCredential>> {
            // The container uses a local port instead of the cluster's database DNS name.
            Ok((class == AuthorityClass::GuestSql).then(|| self.0.clone()))
        }
    }

    async fn wait_for_edit(observer: &mut Client, blockers: &[i32]) -> anyhow::Result<i32> {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let waiter = sqlx::query_scalar(
                    "SELECT pid FROM pg_catalog.pg_locks
                     WHERE NOT granted AND pid <> ALL($1::integer[])
                       AND pg_blocking_pids(pid) && $1
                     LIMIT 1",
                )
                .bind(blockers)
                .fetch_optional(&mut *observer)
                .await?;
                if let Some(pid) = waiter {
                    return Ok(pid);
                }
                tokio::task::yield_now().await;
            }
        })
        .await?
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn sequence_set_replays_committed_result_and_refuses_changed_intent() -> anyhow::Result<()> {
        use chrono::{DateTime, Utc};
        use sqlx::Connection as _;
        use uuid::Uuid;
        use wamn_authentication::authorization::Authorization;
        use wamn_postgres::provisioning_transaction::provisioning_transaction;
        use wamn_test_infrastructure::database;

        const START_PATTERN: &str = "PO-{seq:po,reset=site}";
        let database = database::project().await?;
        let mut admin = database.admin().await?;
        let actor: PrincipalId = "00000000-0000-4000-8000-000000000081".parse()?;
        let config = AppConfig {
            org: "acme".parse()?,
            project: "billing".parse()?,
            env: "dev".parse()?,
            app: "receiving".parse()?,
            grant_cache_seconds: 0,
            screen_topics: std::collections::BTreeMap::new(),
            connections: Vec::new(),
            components: Vec::new(),
        };
        let mut seed = provisioning_transaction(&mut admin).await?;
        sqlx::query(
            "INSERT INTO platform.\"user\" (id, issuer, sub, type, email)
             VALUES ($1, 'https://fixture.example', 'receiver', 'user', 'receiver@example.test')",
        )
        .bind(Uuid::from(actor))
        .execute(&mut *seed)
        .await?;
        sqlx::query(
            "INSERT INTO platform.number_sequence (app, name, pattern, pattern_parts)
             VALUES ($1, 'purchase_order', $2, $3)",
        )
        .bind(config.app.as_str())
        .bind(START_PATTERN)
        .bind(wamn_number_pattern::postgres_parts(
            &wamn_number_pattern::parse(START_PATTERN)?,
        ))
        .execute(&mut *seed)
        .await?;
        seed.commit().await?;

        let credential = LocalGuestCredential(ResolvedCredential {
            database_url: database.login_url(WorkloadRoleFamily::App.login_name())?.to_string(),
            guest_pool_max_size: 3,
            platform_pool_max_size: 1,
            wait_timeout_ms: 2000,
            statement_timeout_ms: 5000,
        });
        let pools = Arc::new(WamnPostgres::with_provider(Arc::new(credential)));
        let authorization = Arc::new(Authorization::new(Arc::clone(&pools)));
        let postgres = OperationHost::new(
            Arc::clone(&pools),
            authorization,
            wamn_engine::engine::MEMORY_CAP_BYTES as u64,
            Arc::new(wamn_blobstore::client::ObjectStorage::default()),
        );
        let project_env_key =
            wamn_registry::project_env_key(&config.org, &config.project, &config.env);
        let routes = AppRoutes {
            postgres: &postgres,
            pools: &pools,
            project: &config.project,
            config: &config,
            project_env_key: &project_env_key,
        };
        let (id, attachment) = sequence_set_route();
        let (counter_id, counter_attachment) = HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == HostOperation::NumberCounterSet)
            .expect("the application serves the number counter set route");
        let call = async |id: &CanonicalName,
                          attachment: &HostAttachment,
                          request_id: &str,
                          value: Value|
               -> anyhow::Result<Value> {
            let caller = AuthenticatedCaller::new(
                id.clone(),
                actor,
                CredentialType::Session,
                false,
                [attachment.reference.clone()].into(),
                None,
            );
            let payload = json!([{"request_id": request_id, "value": value}]);
            serve(attachment, payload, caller, async |attachment, caller, request_id, value| {
                routes.handle(attachment, caller, request_id, &value).await
            })
            .await
            .map_err(|error| anyhow::anyhow!("{error:?}"))
        };
        let set = async |request_id: &str, sequence: &str, pattern: &str| {
            call(id, attachment, request_id, json!({
                "app": config.app.as_str(), "sequence": sequence, "pattern": pattern,
            }))
            .await
        };
        let set_counter = async |request_id: &str, key: &str, value: i64| {
            call(counter_id, counter_attachment, request_id, json!({
                "app": config.app.as_str(), "sequence": "purchase_order",
                "counter": "po", "key": key, "value": value,
            }))
            .await
        };

        let first_pattern = "PO-2/{seq:order}";
        let second_pattern = "PO-3/{seq:order}";
        let other_app = call(id, attachment, "other-app", json!({
            "app": "shipping", "sequence": "purchase_order", "pattern": first_pattern,
        })).await?;
        assert_eq!(other_app[0]["error"]["code"], "invalid_input");
        assert_eq!(other_app[0]["error"]["detail"]["field"], "app");
        let missing = set("first", "missing", first_pattern).await?;
        assert_eq!(missing[0]["error"]["code"], "sequence_not_found");
        assert_eq!(missing[0]["error"]["detail"]["field"], "sequence");
        for (request_id, pattern) in [
            ("change-option", "PO-{seq:po,per=site}"),
            ("change-key", "PO-{seq:po,reset=region}"),
        ] {
            let changed = set(request_id, "purchase_order", pattern).await?;
            assert_eq!(changed[0]["error"]["code"], "pattern_counter_changed");
            assert_eq!(changed[0]["error"]["detail"]["field"], "pattern");
        }

        let mut observer = database::observer(&database.postgres, &database.database).await?;
        let (sequence, original_created_at, original_created_by): (Uuid, DateTime<Utc>, Uuid) =
            sqlx::query_as(
                "SELECT id, created_at, created_by FROM platform.number_sequence
                 WHERE app = $1 AND name = 'purchase_order'",
            )
            .bind(config.app.as_str())
            .fetch_one(&mut observer)
            .await?;

        assert_eq!(set_counter("initial-counter", "site-a", 1).await?[0]["value"]["value"], 1);
        let mut held = admin.begin().await?;
        let blocker: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM platform.number_counter_state
             WHERE sequence_id = $1 AND counter = 'po' AND key_value = 'site-a' FOR UPDATE",
        )
        .bind(sequence)
        .fetch_one(&mut *held)
        .await?;
        let site_a = set_counter("edit-site-a", "site-a", 2);
        tokio::pin!(site_a);
        let blockers = [blocker];
        tokio::select! {
            result = &mut site_a => anyhow::bail!("site A completed before its counter row was released: {result:?}"),
            waiter = wait_for_edit(&mut observer, &blockers) => { waiter?; }
        }
        let site_b = set_counter("edit-site-b", "site-b", 3).await?;
        assert_eq!(site_b[0]["value"]["value"], 3);
        held.commit().await?;
        assert_eq!(site_a.await?[0]["value"]["value"], 2);

        let mut held = admin.begin().await?;
        // Hold the first edit at the sequence row while the other requests start.
        let blocker: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM platform.number_sequence
             WHERE id = $1 FOR UPDATE",
        )
        .bind(sequence)
        .fetch_one(&mut *held)
        .await?;
        let first = set("first", "purchase_order", first_pattern);
        let queued = set("queued", "purchase_order", "PO-3/{field:site}/{seq:order}");
        let counter = set_counter("old-counter", "site-a", 10);
        tokio::pin!(first, queued, counter);
        let blockers = [blocker];
        let first_pid = tokio::select! {
            result = &mut first => anyhow::bail!("the first edit completed before the row lock released: {result:?}"),
            waiter = wait_for_edit(&mut observer, &blockers) => waiter?,
        };
        let blockers = [first_pid];
        let queued_pid = tokio::select! {
            result = &mut first => anyhow::bail!("the first edit completed before the row lock released: {result:?}"),
            result = &mut queued => anyhow::bail!("the second edit completed before the first committed: {result:?}"),
            waiter = wait_for_edit(&mut observer, &blockers) => waiter?,
        };
        let blockers = [first_pid, queued_pid];
        tokio::select! {
            result = &mut first => anyhow::bail!("the first edit completed before the row lock released: {result:?}"),
            result = &mut queued => anyhow::bail!("the second edit completed before the first committed: {result:?}"),
            result = &mut counter => anyhow::bail!("the counter edit completed before the pattern edit committed: {result:?}"),
            waiter = wait_for_edit(&mut observer, &blockers) => { waiter?; }
        }
        held.commit().await?;
        let (first, queued, counter) = tokio::try_join!(first, queued, counter)?;
        assert_eq!(first[0]["value"]["pattern"], first_pattern);
        assert_eq!(queued[0]["error"]["code"], "pattern_fields_added");
        assert_eq!(counter[0]["error"]["code"], "counter_not_found");
        assert_eq!(counter[0]["error"]["detail"]["field"], "counter");
        let second = set("second", "purchase_order", second_pattern).await?;
        assert_eq!(second[0]["value"]["pattern"], second_pattern);
        assert_eq!(set("first", "purchase_order", first_pattern).await?, first);
        let conflict = set("first", "purchase_order", second_pattern).await?;
        assert_eq!(conflict[0]["error"]["code"], "idempotency_conflict");
        assert_eq!(conflict[0]["error"]["detail"]["field"], "request_id");

        let login = database.login_url(WorkloadRoleFamily::App.login_name())?;
        let mut guest = wamn_postgres::connect(login.as_str()).await?;
        let issue = async |guest: &mut sqlx::PgConnection| -> anyhow::Result<i64> {
            let mut transaction = guest.begin().await?;
            wamn_postgres::bind_transaction_identity(
                &mut transaction, &actor, "", config.app.as_str(), None, None,
            )
            .await?;
            let issued = sqlx::query_scalar("SELECT platform.bump_counter($1, 'order', '')")
                .bind(sequence)
                .fetch_one(&mut *transaction)
                .await?;
            transaction.commit().await?;
            Ok(issued)
        };
        let restart = async || {
            call(counter_id, counter_attachment, "restart", json!({
                "app": config.app.as_str(), "sequence": "purchase_order",
                "counter": "order", "key": "", "value": 41,
            }))
            .await
        };
        assert_eq!(issue(&mut guest).await?, 1);
        let restarted = restart().await?;
        assert_eq!(restarted[0]["value"]["value"], 41);
        let last_issued: i64 = sqlx::query_scalar(
            "SELECT last_issued FROM platform.number_counter
             WHERE sequence_id = $1 AND counter = 'order' AND key_value = ''",
        )
        .bind(sequence)
        .fetch_one(&mut observer)
        .await?;
        assert_eq!(last_issued, 1);
        assert_eq!(issue(&mut guest).await?, 41);
        assert_eq!(restart().await?, restarted);
        assert_eq!(issue(&mut guest).await?, 42);

        let (stored, created_at, created_by, updated_at, updated_by):
            (String, DateTime<Utc>, Uuid, DateTime<Utc>, Uuid) = sqlx::query_as(
            "SELECT pattern, created_at, created_by, updated_at, updated_by
             FROM platform.number_sequence WHERE id = $1",
        )
        .bind(sequence)
        .fetch_one(&mut observer)
        .await?;
        assert_eq!(stored, second_pattern);
        assert_eq!((created_at, created_by), (original_created_at, original_created_by));
        assert_ne!(created_by, Uuid::from(actor));
        assert_eq!(updated_by, Uuid::from(actor));

        let changes: Vec<(String, Uuid, DateTime<Utc>, String, String)> = sqlx::query_as(
            "SELECT operation, changed_by, changed_at, before->>'pattern', after->>'pattern'
             FROM platform.number_sequence_history
             WHERE row_key = jsonb_build_object('id', $1::uuid) AND type = 'update'
             ORDER BY position",
        )
        .bind(sequence)
        .fetch_all(&mut observer)
        .await?;
        let [first_change, second_change] = changes.as_slice() else {
            anyhow::bail!("expected a history row for each committed pattern change: {changes:?}");
        };
        for ((operation, changed_by, _, before, after), expected) in [
            (first_change, (START_PATTERN, first_pattern)),
            (second_change, (first_pattern, second_pattern)),
        ] {
            assert_eq!(operation, attachment.operation.as_str());
            assert_eq!(*changed_by, Uuid::from(actor));
            assert_eq!((before.as_str(), after.as_str()), expected);
        }
        assert_eq!(updated_at, second_change.2);

        let gapless_pattern = "PO-{seq:retired,gapless}";
        let introduced = set("add-gapless", "purchase_order", gapless_pattern).await?;
        assert_eq!(introduced[0]["value"]["pattern"], gapless_pattern);
        let mut previous_reader = guest.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut previous_reader, &actor, "", config.app.as_str(), None, None,
        )
        .await?;
        let read_pattern: String =
            sqlx::query_scalar("SELECT pattern FROM platform.number_sequence WHERE id = $1")
                .bind(sequence)
                .fetch_one(&mut *previous_reader)
                .await?;
        assert_eq!(read_pattern, gapless_pattern);
        let retired = set("retire-gapless", "purchase_order", second_pattern).await?;
        assert_eq!(retired[0]["value"]["pattern"], second_pattern);
        let issued: i64 = sqlx::query_scalar("SELECT platform.bump_counter($1, 'retired', '')")
            .bind(sequence)
            .fetch_one(&mut *previous_reader)
            .await?;
        assert_eq!(issued, 1);
        let changed = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            set("return-with-default", "purchase_order", "PO-{seq:retired}"),
        )
        .await??;
        assert_eq!(changed[0]["error"]["code"], "pattern_counter_changed");
        previous_reader.commit().await?;
        let restored = set("restore-gapless", "purchase_order", gapless_pattern).await?;
        assert_eq!(restored[0]["value"]["pattern"], gapless_pattern);
        let mut read = guest.begin().await?;
        wamn_postgres::bind_transaction_identity(
            &mut read,
            &actor,
            "",
            config.app.as_str(),
            None,
            None,
        )
        .await?;
        let number: String = sqlx::query_scalar("SELECT platform.peek_number('purchase_order')")
            .fetch_one(&mut *read)
            .await?;
        assert_eq!(number, "PO-1");
        read.rollback().await?;
        Ok(())
    }

    #[test]
    fn counter_set_request_id_nul_message() {
        let refusal = number_set_refusal(&NumberSetRefusal::RequestIdContainsNul);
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
