//! Project schema initialization and workload grants.

use std::sync::LazyLock;

use postgres_protocol::escape::{escape_identifier, escape_literal};
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;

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
            wamn_identity_protocol::PlatformComponent::Executor.principal_id(),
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
    principal: wamn_principal::PrincipalId,
) -> String {
    format!(
        "INSERT INTO platform.login_principal(login,principal_id) VALUES ({login}, '{principal}') ON CONFLICT(login) DO UPDATE SET principal_id=EXCLUDED.principal_id;",
        login = escape_literal(login.as_str()),
    )
}

pub(crate) fn revoke_default_function_execute_sql(quoted_login: &str) -> String {
    format!(
        "ALTER DEFAULT PRIVILEGES FOR ROLE {quoted_login} REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;"
    )
}

/// Grant the host's platform work and retention within one project database.
pub fn grant_platform_surface_sql() -> String {
    let role = escape_identifier(wamn_role::PLATFORM_ROLE);
    format!(
        "GRANT USAGE ON SCHEMA platform, catalog, wamn_run, wamn_history, wamn_authority TO {role}; \
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA platform, catalog, wamn_run TO {role}; \
         GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA platform, catalog, wamn_run TO {role}; \
         GRANT SELECT, INSERT, UPDATE ON wamn_history.pruning_watermark TO {role}; \
         REVOKE ALL ON platform.login_principal FROM {role}; \
         GRANT EXECUTE ON FUNCTION platform.prune_tx_identity() TO {role}; \
         REVOKE DELETE ON platform.pat, platform.role FROM {role}; \
         REVOKE UPDATE, DELETE ON platform.connection_event FROM {role}; \
         REVOKE INSERT, UPDATE, DELETE ON platform.connection_event_type, platform.connection_event_outcome FROM {role}; \
         REVOKE DELETE ON wamn_run.run FROM {role}; \
         GRANT EXECUTE ON FUNCTION wamn_authority.current_identity(), wamn_authority.current_principal_id(), \
           wamn_authority.current_role(), wamn_authority.current_app() TO {role}; \
         GRANT EXECUTE ON FUNCTION wamn_history.row_image(record), \
           wamn_history.timestamptz_image(timestamptz) TO {role};",
    )
}

/// The per-project authorization and configuration schema, applied to a project
/// database after its catalog schema.
///
/// Every relation it creates carries a stamp trigger that calls
/// `wamn_history.stamp_row()`, so the applier installs
/// `deploy/sql/record-history.sql` first. `CATALOG_SCHEMA_SQL` carries that
/// file, so an applier that applied the catalog schema already holds it
/// (`wamn-0h0g.9.15`).
pub const APP_SCHEMA_SQL: &str = concat!(
    include_str!("../../../deploy/sql/app-schema.sql"),
    include_str!("../../../deploy/sql/definer-privileges.sql"),
);

/// Complete catalog bootstrap for a fresh project database.
pub const CATALOG_SCHEMA_SQL: &str = concat!(
    include_str!("../../../deploy/sql/catalog-schema-prefix.sql"),
    include_str!("../../../deploy/sql/reject-immutable-row-change.sql"),
    include_str!("../../../deploy/sql/record-history.sql"),
    include_str!("../../../deploy/sql/record-history-app-grants.sql"),
    include_str!("../../../deploy/sql/catalog-schema.sql"),
    include_str!("../../../deploy/sql/definer-privileges.sql"),
);

/// Create shared project roles before selecting the database owner.
pub fn ensure_project_roles_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        wamn_postgres::ensure_acl_roles_sql(&[APP_ROLE, wamn_role::PLATFORM_ROLE])
    });
    &SQL
}

pub fn stable_surface_sql(family: WorkloadRoleFamily) -> Option<String> {
    match family {
        WorkloadRoleFamily::Platform => Some(grant_platform_surface_sql()),
        _ => None,
    }
}

use wamn_role::APP_ROLE;

/// Keep database CONNECT privileges on individual logins. Shared ACL roles cannot connect.
pub fn privilege_sql(database: &str) -> String {
    let db = escape_identifier(database);
    format!(
        "REVOKE CONNECT, TEMPORARY ON DATABASE {db} FROM PUBLIC; \
         REVOKE CONNECT ON DATABASE {db} FROM {app};\n",
        app = escape_identifier(APP_ROLE),
    )
}

/// Grant each project login its database surface once CloudNativePG has created it.
pub async fn grant(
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
pub async fn install_project(client: &mut sqlx::PgConnection) -> anyhow::Result<bool> {
    use sqlx::Connection as _;

    let login = wamn_postgres::migration_scope::require_project_login(client).await?;
    let mut tx = client.begin().await?;
    let present: bool = sqlx::query_scalar(r#"SELECT to_regclass('platform."user"') IS NOT NULL"#)
        .fetch_one(&mut *tx)
        .await?;
    if !present {
        for sql in [
            CATALOG_SCHEMA_SQL,
            APP_SCHEMA_SQL,
            include_str!("../../../deploy/sql/run-state.sql"),
            include_str!("../../../deploy/sql/run-queue.sql"),
            ensure_project_roles_sql(),
        ] {
            sqlx::raw_sql(sql).execute(&mut *tx).await?;
        }
        for surface in [
            crate::project_migration::grants_sql(&login),
            grant_platform_surface_sql(),
        ] {
            sqlx::raw_sql(sqlx::AssertSqlSafe(surface))
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(!present)
}
