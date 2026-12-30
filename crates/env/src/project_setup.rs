//! Project schema initialization and workload grants.

use std::sync::LazyLock;

use anyhow::Context as _;
use postgres_protocol::escape::{escape_identifier, escape_literal};
use sqlx::{Connection as _, PgConnection, migrate::Migrator};
use tokio::time::Instant;
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::{migrations, package_lock_key, record_history_sql};
use wamn_role::APP_ROLE;

pub(crate) const PROJECT_MIGRATIONS: Migrator = sqlx::migrate!("../../deploy/sql/project");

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
        "GRANT {privileges} ON DATABASE {} TO {};",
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

/// Create shared project roles before selecting the database owner.
fn ensure_project_roles_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        wamn_postgres::ensure_acl_roles_sql(&[APP_ROLE, wamn_role::PLATFORM_ROLE])
    });
    &SQL
}

/// Only initdb creates the migration role. CloudNativePG enables login later.
pub(crate) fn initialize_roles_sql() -> String {
    format!(
        "{} CREATE ROLE {} NOLOGIN NOINHERIT;",
        ensure_project_roles_sql(),
        escape_identifier(WorkloadRoleFamily::Migration.login_name()),
    )
}

pub(crate) fn grant_switch_wal_sql() -> String {
    format!(
        "GRANT EXECUTE ON FUNCTION pg_catalog.pg_switch_wal() TO {};",
        escape_identifier(WorkloadRoleFamily::Migration.login_name()),
    )
}

fn stable_surface_sql(family: WorkloadRoleFamily) -> Option<&'static str> {
    match family {
        WorkloadRoleFamily::Platform => {
            Some(include_str!("../../../deploy/sql/project-platform-grants.sql"))
        }
        _ => None,
    }
}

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
async fn grant(project: &mut PgConnection, database: &str) -> anyhow::Result<()> {
    for family in WorkloadRoleFamily::ALL {
        let login = family.login_name().parse()?;
        wamn_postgres::connection_readiness::wait_role(project, &login).await?;
        if let Some(sql) = stable_surface_sql(family) {
            sqlx::raw_sql(sql).execute(&mut *project).await?;
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(grant_workload_login_sql(
            family, database, &login,
        )))
        .execute(&mut *project)
        .await?;
    }
    Ok(())
}

/// Install or update the project schema as the database owner.
pub(crate) async fn install_project(
    client: &mut PgConnection,
    database: &str,
) -> anyhow::Result<()> {
    install_project_with(client, database, PROJECT_MIGRATIONS).await
}

pub(crate) async fn install_project_with(
    client: &mut PgConnection,
    database: &str,
    migrator: Migrator,
) -> anyhow::Result<()> {
    let login = wamn_postgres::migration_scope::require_project_login(client).await?;
    let lock = migrations::lock_session(
        client,
        &package_lock_key(database),
        Instant::now() + crate::apply_package::SCHEMA_LOCK_TIMEOUT,
    )
    .await?;
    let result = apply_project_sql(client, database, &login, migrator).await;
    let unlock = migrations::unlock_session(client, lock).await;
    result?;
    unlock
}

async fn apply_project_sql(
    client: &mut PgConnection,
    database: &str,
    login: &wamn_role::LoginName,
    migrator: Migrator,
) -> anyhow::Result<()> {
    apply_project_migrations(client, migrator).await?;
    apply_project_grants(client, database, login).await
}

/// Prepare the project database and apply pending migrations.
pub(crate) async fn apply_project_migrations(
    client: &mut PgConnection,
    migrator: Migrator,
) -> anyhow::Result<()> {
    sqlx::raw_sql(ensure_project_roles_sql())
        .execute(&mut *client)
        .await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(record_history_sql()))
        .execute(&mut *client)
        .await?;
    sqlx::raw_sql(include_str!("../../../deploy/sql/record-history-app-grants.sql"))
        .execute(&mut *client)
        .await?;
    migrations::run(client, migrator, migrations::platform_history_table("project"))
        .await
        .context("apply project migrations")?;
    sqlx::raw_sql("DROP TABLE IF EXISTS wamn_authority.project_schema_revision")
        .execute(client)
        .await
        .context("drop the obsolete project schema revision table")?;
    Ok(())
}

pub(crate) async fn apply_project_grants(
    client: &mut PgConnection,
    database: &str,
    login: &wamn_role::LoginName,
) -> anyhow::Result<()> {
    // The move must see writes that commit while it waits for the old tables.
    let mut tx = client
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await?;
    let move_counters: bool =
        sqlx::query_scalar("SELECT to_regclass('platform.number_counter_state') IS NULL")
            .fetch_one(&mut *tx)
            .await?;
    if move_counters {
        sqlx::raw_sql(include_str!("../../../deploy/sql/project-numbering.sql"))
            .execute(&mut *tx)
            .await?;
        crate::env_sql_effects::move_number_counters(&mut tx).await?;
    }
    let install_renderer: bool =
        sqlx::query_scalar("SELECT to_regprocedure('platform.next_number(text,json)') IS NULL")
            .fetch_one(&mut *tx)
            .await?;
    if install_renderer {
        sqlx::raw_sql(include_str!(
            "../../../deploy/sql/project-number-patterns.sql"
        ))
        .execute(&mut *tx)
        .await?;
        crate::env_sql_effects::backfill_number_patterns(&mut tx).await?;
        sqlx::raw_sql(include_str!(
            "../../../deploy/sql/project-number-rendering.sql"
        ))
        .execute(&mut *tx)
        .await?;
    }
    sqlx::raw_sql(include_str!("../../../deploy/sql/project-grants.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../../../deploy/sql/definer-privileges.sql"))
        .execute(&mut *tx)
        .await?;
    for sql in [
        crate::project_migration::grants_sql(login),
        privilege_sql(database),
    ] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    grant(client, database).await
}
