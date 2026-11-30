//! Prune expired record history from one project database.
//!
//! A relation keeps its entries for n whole days when its
//! `wamn_record_history_log` trigger argument is `P<n>D`. Pruning reads that
//! argument from `pg_trigger` and skips an `unlimited` relation.
//!
//! The caller supplies a connection to the project database. Pruning needs
//! `DELETE` and `SELECT (row_key, position, changed_at, transaction_id)` on the
//! history tables, plus read and write access to the pruning watermark.
//!
//! Each batch runs in its own transaction. The transaction binds
//! `wamn:audit-retention` as the actor and the operation, and it takes the audit
//! retention lock before it reads `pg_trigger`. Package apply takes the same
//! lock while it changes a log trigger, so the policy holds until the delete
//! commits.
//!
//! The cutoff is the transaction timestamp less n days, in UTC. An entry older
//! than the cutoff goes only when no earlier entry of its row is at or after
//! the cutoff. The delete advances the pruning watermark in the same
//! transaction.

use sqlx::Connection as _;
use sqlx::PgConnection as Client;
pub(super) mod plan;
use plan::prune_history_sql;

use anyhow::Context as _;
use postgres_protocol::escape::{escape_identifier, escape_literal};

use crate::audit_retention::{
    AUDIT_RETENTION_LOCK_KEY, AUDIT_RETENTION_LOCK_SQL, AUDIT_RETENTION_TARGETS_SQL,
    WRITE_LOG_RETENTION_SQL, WRITE_LOG_RETENTION_TARGET_SQL,
};
use wamn_package::record_history::LOG_TRIGGER;
use wamn_postgres::bind_platform_principal;
use wamn_principal::PlatformComponent;

const BATCH_SIZE: u32 = 1000;

/// Prune history tables in byte order of schema and relation.
///
/// Prune one batch per table per round. Start a new round after a full batch.
/// Keep the last completed table as the position. If the first table fails,
/// keep its position so the next pass can reach other tables. Clear the
/// position at the end of the list.
///
/// # Errors
/// Return an error if the retention policy cannot be read or applied.
pub async fn prune(
    client: &mut Client,
    position: &mut Option<(String, String)>,
) -> anyhow::Result<()> {
    let mut first = true;
    let mut full_batch = false;
    loop {
        let mut transaction = client
            .begin()
            .await
            .context("begin a record history retention transaction")?;
        bind_platform_principal(&mut transaction, PlatformComponent::AuditRetention)
            .await
            .context("bind wamn:audit-retention as the actor")?;
        sqlx::raw_sql("SET LOCAL TimeZone = 'UTC'")
            .execute(&mut *transaction)
            .await
            .context("set the retention time zone")?;
        sqlx::query(AUDIT_RETENTION_LOCK_SQL)
            .bind(AUDIT_RETENTION_LOCK_KEY)
            .fetch_one(&mut *transaction)
            .await
            .context("lock the audit retention source")?;
        let target =
            sqlx::query_as::<_, (String, String, String, String)>(AUDIT_RETENTION_TARGETS_SQL)
                .bind(LOG_TRIGGER)
                .bind(position.as_ref().map(|(schema, _)| schema.as_str()))
                .bind(position.as_ref().map(|(_, relation)| relation.as_str()));
        let next = target
            .fetch_optional(&mut *transaction)
            .await
            .context("read the next record history retention policy")?;
        let Some((schema, relation, history, days)) = next else {
            transaction
                .commit()
                .await
                .context("end record history retention")?;
            *position = None;
            if std::mem::take(&mut full_batch) {
                continue;
            }
            return Ok(());
        };
        let days = days.parse::<i32>().with_context(|| {
            format!("the retention P{days}D of {schema}.{relation} has too many days")
        });
        let table = format!(
            "{}.{}",
            escape_identifier(&schema),
            escape_identifier(&history)
        );
        let mut next = Some((schema, relation));
        if first {
            *position = next.take();
            first = false;
        }
        let removed: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(prune_history_sql(&table)))
            .bind(days?)
            .bind(i64::from(BATCH_SIZE))
            .fetch_one(&mut *transaction)
            .await
            .with_context(|| format!("prune {table}"))?;
        transaction
            .commit()
            .await
            .with_context(|| format!("commit the pruning of {table}"))?;
        if next.is_some() {
            *position = next;
        }
        full_batch |= removed == i64::from(BATCH_SIZE);
    }
}

/// Expire write log claims older than 30 days, including unknown outcomes.
///
/// # Errors
/// Return an error if the transaction cannot check for the table or delete claims.
pub async fn expire_write_log(client: &mut Client) -> anyhow::Result<()> {
    loop {
        let mut transaction = client.begin().await.context("begin write log retention")?;
        bind_platform_principal(&mut transaction, PlatformComponent::AuditRetention)
            .await
            .context("bind wamn:audit-retention as the actor")?;
        sqlx::query(AUDIT_RETENTION_LOCK_SQL)
            .bind(AUDIT_RETENTION_LOCK_KEY)
            .fetch_one(&mut *transaction)
            .await
            .context("lock write log retention")?;
        let removed = if sqlx::query(WRITE_LOG_RETENTION_TARGET_SQL)
            .fetch_optional(&mut *transaction)
            .await
            .context("find the write log retention target")?
            .is_some()
        {
            sqlx::query(WRITE_LOG_RETENTION_SQL)
                .bind(i64::from(BATCH_SIZE))
                .execute(&mut *transaction)
                .await
                .context("prune write log claims older than 30 days")?
                .rows_affected()
        } else {
            0
        };
        transaction
            .commit()
            .await
            .context("commit write log retention")?;
        if removed < u64::from(BATCH_SIZE) {
            return Ok(());
        }
    }
}
