//! Session exclusion and SQLx migration execution.

use std::time::Duration;

use anyhow::Context as _;
use sqlx::PgConnection as Client;
use sqlx::migrate::Migrate as _;
use tokio::time::{Instant, timeout_at};
use wamn_package::record_history::STAMP_TRIGGER;

/// Name the history table for a platform migration sequence.
pub fn platform_history_table(sequence: &str) -> String {
    let digest = wamn_digest::canonical_json_sha256(&serde_json::json!(["platform", sequence]));
    format!("wamn_history.migration_{}", &digest.hex()[..40])
}

/// Apply one SQLx sequence to its own history table.
/// The caller owns a dedicated session and holds schema exclusion.
pub async fn run(
    client: &mut Client,
    mut migrator: sqlx::migrate::Migrator,
    table: String,
) -> anyhow::Result<usize> {
    migrator.dangerous_set_table_name(table.clone());
    migrator.set_locking(false);
    client.ensure_migrations_table(&table).await?;
    let query = format!("SELECT count(*) FROM {table}");
    let before: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(query.clone()))
        .fetch_one(&mut *client)
        .await?;
    migrator.run_direct(None, client, false).await?;
    let after: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .fetch_one(client)
        .await?;
    Ok(usize::try_from(after - before)?)
}

/// Take a session lock for a text key. The lock lasts across transactions.
///
/// # Errors
/// Returns an error if a query fails or the lock deadline expires.
pub async fn lock_session(
    client: &mut Client,
    key_text: &str,
    deadline: Instant,
) -> anyhow::Result<i64> {
    let mut reported_holders = None;
    timeout_at(deadline, async {
        let key: i64 = sqlx::query_scalar("SELECT hashtextextended($1, 0)")
            .bind(key_text)
            .fetch_one(&mut *client)
            .await
            .context("read migration lock key")?;
        let mut delay = Duration::from_millis(25);
        loop {
            if sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
                .bind(key)
                .fetch_one(&mut *client)
                .await
                .context("try migration session lock")?
            {
                return Ok(key);
            }
            let holders = sqlx::query_scalar::<_, Option<i32>>(
                "SELECT pid FROM pg_locks WHERE locktype='advisory' AND granted \
                 AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) \
                 AND classid::bigint=(($1::bigint >> 32) & 4294967295) \
                 AND objid::bigint=($1::bigint & 4294967295) AND objsubid=1 ORDER BY pid",
            )
            .bind(key)
            .fetch_all(&mut *client)
            .await
            .context("read migration lock holders")?;
            if reported_holders.as_ref() != Some(&holders) {
                tracing::info!(key = key_text, ?holders, "waiting for migration lock");
                reported_holders = Some(holders);
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_millis(250));
        }
    })
    .await
    .with_context(|| {
        format!(
            "timed out waiting for migration lock {key_text}. Last observed PostgreSQL holders: {reported_holders:?}"
        )
    })?
}

/// Release a session lock acquired by [`lock_session`].
pub async fn unlock_session(client: &mut Client, key: i64) -> anyhow::Result<()> {
    let unlocked: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
        .bind(key)
        .fetch_one(client)
        .await
        .context("release migration lock")?;
    anyhow::ensure!(unlocked, "session did not hold migration lock {key}");
    Ok(())
}

/// Create SQLx's history with platform-owned audit and immutable migration identity.
/// Only SQLx's elapsed-time update remains writable after insertion.
pub async fn prepare_history(
    connection: &mut sqlx::PgConnection,
    table: &str,
    login: &wamn_role::LoginName,
) -> anyhow::Result<()> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(table)
        .fetch_one(&mut *connection)
        .await?;
    if !exists {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(r#"CREATE TABLE {table} (
            version BIGINT PRIMARY KEY,
            description TEXT NOT NULL,
            installed_on TIMESTAMPTZ NOT NULL DEFAULT now(),
            success BOOLEAN NOT NULL,
            checksum BYTEA NOT NULL,
            execution_time BIGINT NOT NULL,
            created_at TIMESTAMPTZ NOT NULL,
            created_by UUID NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT,
            updated_at TIMESTAMPTZ NOT NULL,
            updated_by UUID NOT NULL REFERENCES platform."user" (id) ON DELETE RESTRICT
        );
        CREATE TRIGGER {STAMP_TRIGGER} BEFORE INSERT OR UPDATE ON {table}
            FOR EACH ROW EXECUTE FUNCTION wamn_history.stamp_row('created_at','created_by','updated_at','updated_by');
        CREATE TRIGGER migration_immutable BEFORE UPDATE OR DELETE ON {table}
            FOR EACH ROW EXECUTE FUNCTION wamn_history.guard_sqlx_migration();"#)))
            .execute(&mut *connection).await?;
    }
    let role = postgres_protocol::escape::escape_identifier(login.as_str());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "GRANT SELECT, INSERT, UPDATE (execution_time) ON {table} TO {role}"
    )))
    .execute(connection)
    .await?;
    Ok(())
}
