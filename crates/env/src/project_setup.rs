//! Project schema initialization and workload grants.

use std::sync::LazyLock;

use postgres_protocol::escape::{escape_identifier, escape_literal};
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::record_history_sql;
use wamn_routes::{HostOperation, HostRouteSet};

/// Idempotently create or harden one stable workload ACL role as NOLOGIN.
pub fn ensure_workload_acl_role_sql(family: WorkloadRoleFamily) -> String {
    if family == WorkloadRoleFamily::Migration {
        String::new()
    } else {
        ensure_project_roles_sql().to_owned()
    }
}

/// Grant database access after CNPG creates this login.
pub fn grant_workload_login_sql(
    family: WorkloadRoleFamily,
    database: &str,
    role: &wamn_role::LoginName,
) -> String {
    let privileges = if family == WorkloadRoleFamily::Migration {
        "CONNECT, CREATE"
    } else {
        "CONNECT"
    };
    let mut grants = format!(
        "{} GRANT {privileges} ON DATABASE {} TO {};",
        stable_surface_sql(family).unwrap_or_else(|| ensure_workload_acl_role_sql(family)),
        escape_identifier(database),
        escape_identifier(role.as_str())
    );
    if family == WorkloadRoleFamily::Platform {
        grants.push_str(&login_principal_sql(
            role,
            wamn_identity_protocol::PlatformComponent::Executor,
        ));
    }
    if family == WorkloadRoleFamily::Migration {
        grants.push_str(&revoke_default_function_execute_sql(&escape_identifier(
            role.as_str(),
        )));
    }
    grants
}

pub(crate) fn login_principal_sql(
    login: &wamn_role::LoginName,
    component: wamn_principal::PlatformComponent,
) -> String {
    format!(
        "INSERT INTO platform.login_principal(login,principal_id) VALUES ({login}, wamn_authority.platform_principal({principal})) ON CONFLICT(login) DO UPDATE SET principal_id=EXCLUDED.principal_id;",
        login = escape_literal(login.as_str()),
        principal = escape_literal(&component.principal_name()),
    )
}

pub(crate) fn revoke_default_function_execute_sql(quoted_login: &str) -> String {
    format!(
        "ALTER DEFAULT PRIVILEGES FOR ROLE {quoted_login} REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;"
    )
}

const PLATFORM_SURFACE_SQL: &str = include_str!("../../../deploy/sql/project-platform-grants.sql");

/// The per-project authorization and configuration schema, applied to a project
/// database after its catalog schema.
///
/// The catalog bootstrap installs record history before this schema installs
/// the triggers for its stamped relations.
pub(crate) fn app_schema_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let operation = |route| {
            HostRouteSet::App
                .attachments()
                .find(|(_, attachment)| attachment.route.operation == route)
                .expect("the numbering route is registered")
                .1
                .operation
                .as_str()
        };
        concat!(
            include_str!("../../../deploy/sql/app-schema.sql"),
            include_str!("../../../deploy/sql/definer-privileges.sql"),
        )
        .replace(
            "'__NUMBER_COUNTER_SET_OPERATION__'",
            &escape_literal(operation(HostOperation::NumberCounterSet)),
        )
        .replace(
            "'__NUMBER_SEQUENCE_SET_OPERATION__'",
            &escape_literal(operation(HostOperation::NumberSequenceSet)),
        )
    });
    &SQL
}

/// Complete catalog bootstrap for a fresh project database.
pub(crate) fn catalog_schema_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        [
            include_str!("../../../deploy/sql/catalog-schema-prefix.sql"),
            &include_str!("../../../deploy/sql/reject-immutable-row-change.sql")
                .replace("__SCHEMA__", "catalog"),
            &record_history_sql(),
            include_str!("../../../deploy/sql/record-history-app-grants.sql"),
            include_str!("../../../deploy/sql/catalog-schema.sql"),
            include_str!("../../../deploy/sql/definer-privileges.sql"),
        ]
        .concat()
    });
    &SQL
}

/// Create shared project roles before selecting the database owner.
pub(crate) fn ensure_project_roles_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        wamn_postgres::ensure_acl_roles_sql(&[APP_ROLE, wamn_role::PLATFORM_ROLE])
    });
    &SQL
}

pub(crate) fn stable_surface_sql(family: WorkloadRoleFamily) -> Option<String> {
    match family {
        WorkloadRoleFamily::Platform => Some(PLATFORM_SURFACE_SQL.to_owned()),
        _ => None,
    }
}

use wamn_role::APP_ROLE;

/// Keep database CONNECT privileges on individual logins. Shared ACL roles cannot connect.
pub(crate) fn privilege_sql(database: &str) -> String {
    let db = escape_identifier(database);
    format!(
        "REVOKE CONNECT, TEMPORARY ON DATABASE {db} FROM PUBLIC; \
         REVOKE CONNECT ON DATABASE {db} FROM {app};\n",
        app = escape_identifier(APP_ROLE),
    )
}

/// Grant each project login its database surface once CloudNativePG has created it.
pub(crate) async fn grant(
    project: &mut sqlx::PgConnection,
    connections: &[(
        WorkloadRoleFamily,
        wamn_postgres::database::ConnectionConfig,
    )],
) -> anyhow::Result<()> {
    for (family, connection) in connections {
        wamn_postgres::connection_readiness::wait_role(project, &connection.username).await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(
            crate::project_setup::grant_workload_login_sql(
                *family,
                &connection.database,
                &connection.username,
            ),
        ))
        .execute(&mut *project)
        .await?;
    }
    Ok(())
}

/// Bootstrap the project schemas in one transaction as the database owner.
pub(crate) async fn install_project(client: &mut sqlx::PgConnection) -> anyhow::Result<()> {
    use sqlx::Connection as _;

    let login = wamn_postgres::migration_scope::require_project_login(client).await?;
    let mut tx = client.begin().await?;
    let present: bool = sqlx::query_scalar(r#"SELECT to_regclass('platform."user"') IS NOT NULL"#)
        .fetch_one(&mut *tx)
        .await?;
    if !present {
        for sql in [
            catalog_schema_sql(),
            app_schema_sql(),
            include_str!("../../../deploy/sql/run-state.sql"),
            include_str!("../../../deploy/sql/run-queue.sql"),
            ensure_project_roles_sql(),
            PLATFORM_SURFACE_SQL,
        ] {
            sqlx::raw_sql(sql).execute(&mut *tx).await?;
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(crate::project_migration::grants_sql(
            &login,
        )))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}
