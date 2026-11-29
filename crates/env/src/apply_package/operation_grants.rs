//! Create the built-in role `admin` during package installation.

use anyhow::Context as _;
use wamn_postgres::operation_grant_lock::lock_operation_grants;

const PLATFORM_BASE_GRANTS_MISSING: &str = "wamn-operation-grants-platform-base-grants-missing";

const OPERATION_GRANT_TRANSACTION_PRELUDE_SQL: &str = "SET LOCAL row_security = off";

fn operation_base_grants_requirements_sql() -> String {
    format!(
        "DO $operation_base_grants$ BEGIN \
           IF pg_catalog.to_regclass('platform.role') IS NULL \
              OR pg_catalog.to_regclass('platform.permission') IS NULL THEN \
             RAISE EXCEPTION USING ERRCODE = '55000', \
               MESSAGE = '{PLATFORM_BASE_GRANTS_MISSING}'; \
           END IF; \
         END $operation_base_grants$;"
    )
}

const ENSURE_ADMIN_ROLE_SQL: &str = "INSERT INTO platform.role (name) \
     VALUES ('admin') ON CONFLICT (name) DO NOTHING";

/// Create the built-in `admin` role if it does not exist. `admin` has no permission rows.
pub(super) async fn ensure_admin_role(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project_env_key: &wamn_registry::ProjectEnvKey,
) -> anyhow::Result<()> {
    lock_operation_grants(tx, project_env_key)
        .await
        .context("lock the project operation-grant carrier")?;
    sqlx::raw_sql(OPERATION_GRANT_TRANSACTION_PRELUDE_SQL)
        .execute(&mut **tx)
        .await
        .map(drop)
        .context("disable row filtering for the admin role write")?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(operation_base_grants_requirements_sql()))
        .execute(&mut **tx)
        .await
        .map(drop)
        .context("verify the application authorization base grants")?;
    sqlx::query(ENSURE_ADMIN_ROLE_SQL)
        .execute(&mut **tx)
        .await
        .context("create the admin role")?;
    Ok(())
}
