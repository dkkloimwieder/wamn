use std::time::Duration;

use sqlx::{Connection as _, PgConnection, Postgres, Transaction, types::Uuid};
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_postgres::{bind_transaction_identity, connect};
use wamn_principal::PrincipalId;
use wamn_test_infrastructure::{containers::start_postgres, database};

use crate::configuration::SequenceDefault;
use crate::env::database::DatabaseConnection;
use crate::env_sql_effects::create_number_sequences;
use crate::project_setup::{
    PROJECT_MIGRATIONS, apply_project_grants, apply_project_migrations, install_project,
};
use crate::registry::lifecycle_lock::LifecycleLock;

const APP: &str = "receiving";
// SQL embedded in a guest component built before the storage change.
const LEGACY_NEXT: &str = "SELECT platform.bump_counter($1::text::uuid, $2, $3)";
const LEGACY_PEEK: &str = "SELECT value FROM platform.number_counter
    WHERE sequence_id = $1::text::uuid AND counter = $2 AND key_value = $3";

async fn begin<'a>(
    guest: &'a mut PgConnection,
    principal: &PrincipalId,
) -> anyhow::Result<Transaction<'a, Postgres>> {
    let mut transaction = guest.begin().await?;
    bind_transaction_identity(&mut transaction, principal, "", APP, None, None).await?;
    Ok(transaction)
}

async fn issue(
    transaction: &mut Transaction<'_, Postgres>,
    id: &str,
    counter: &str,
) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(LEGACY_NEXT)
        .bind(id)
        .bind(counter)
        .bind("")
        .fetch_one(&mut **transaction)
        .await?)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn numbering_rollbacks_and_concurrent_issuance() -> anyhow::Result<()> {
    let project = database::project().await?;
    let owner = project.login_url(WorkloadRoleFamily::Migration.login_name())?;
    let lock = LifecycleLock::open(
        DatabaseConnection::Direct(owner.as_str()),
        &"acme".parse()?,
        &"dev".parse()?,
    )
    .await?;
    create_number_sequences(
        &lock,
        &[SequenceDefault {
            app: APP.parse()?,
            name: "orders".into(),
            pattern: "PO-{seq:n}{seq:g,gapless}".into(),
        }],
    )
    .await?;
    lock.release().await;

    let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
    let mut one = connect(login.as_str()).await?;
    let mut two = connect(login.as_str()).await?;
    let mut admin = project.admin().await?;
    let principal =
        wamn_test_infrastructure::identity::platform_principal_id(&mut admin, "wamn:provisioning")
            .await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let id: String = sqlx::query_scalar(
        "SELECT id::text FROM platform.number_sequence WHERE app = $1 AND name = 'orders'",
    )
    .bind(APP)
    .fetch_one(&mut observer)
    .await?;
    let peek = async |observer: &mut PgConnection| -> anyhow::Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT last_issued FROM platform.number_counter
             WHERE sequence_id = $1::text::uuid AND counter = 'n' AND key_value = ''",
        )
        .bind(&id)
        .fetch_one(observer)
        .await?)
    };
    assert_eq!(peek(&mut observer).await?, None);

    let mut a = begin(&mut one, &principal).await?;
    assert_eq!(issue(&mut a, &id, "n").await?, 1);
    assert_eq!(issue(&mut a, &id, "g").await?, 1);
    let mut b = begin(&mut two, &principal).await?;
    // A still owns its transaction and B must take a different number.
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), issue(&mut b, &id, "n")).await??,
        2
    );
    assert_eq!(peek(&mut observer).await?, Some(2));
    b.commit().await?;
    a.rollback().await?;

    let mut a = begin(&mut one, &principal).await?;
    assert_eq!(issue(&mut a, &id, "n").await?, 3);
    assert_eq!(issue(&mut a, &id, "g").await?, 1);
    a.rollback().await?;
    assert_eq!(peek(&mut observer).await?, Some(3));
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn numbering_reset_waits_for_assignment_before_clearing_keys() -> anyhow::Result<()> {
    let project = database::project().await?;
    let owner_url = project.login_url(WorkloadRoleFamily::Migration.login_name())?;
    let mut owner = connect(owner_url.as_str()).await?;
    let principal =
        wamn_test_infrastructure::identity::platform_principal_id(&mut owner, "wamn:provisioning")
            .await?;
    let mut seed =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut owner).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO platform.number_sequence (app, name, pattern)
         VALUES ($1, 'orders', 'PO-{seq:s}-{seq:g,gapless}-{seq:n,per=customer}') RETURNING id",
    )
    .bind(APP)
    .fetch_one(&mut *seed)
    .await?;
    sqlx::query("SELECT platform.ensure_number_counter_sequences($1, ARRAY['s'])")
        .bind(id)
        .execute(&mut *seed)
        .await?;
    seed.commit().await?;
    let id_text = id.to_string();

    let reset_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut owner)
        .await?;
    let guest_url = project.login_url(WorkloadRoleFamily::App.login_name())?;
    let mut guest = connect(guest_url.as_str()).await?;
    let assign = async |tx: &mut Transaction<'_, Postgres>, key: &str| -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT platform.assign_counter($1, 'n', $2)")
                .bind(id)
                .bind(key)
                .fetch_one(&mut **tx)
                .await?,
        )
    };
    let mut first = begin(&mut guest, &principal).await?;
    assert_eq!(assign(&mut first, "before-reset").await?, 1);
    first.commit().await?;

    let mut writer = begin(&mut guest, &principal).await?;
    // The sequence lookup holds a read lock on the counter table.
    assert_eq!(issue(&mut writer, &id_text, "s").await?, 1);
    let reset = sqlx::query("SELECT platform.reset_number_counters()").execute(&mut owner);
    tokio::pin!(reset);
    tokio::select! {
        result = &mut reset => {
            result?;
            anyhow::bail!("numbering reset finished while a guest still held a sequence number");
        }
        result = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (
                         SELECT FROM pg_locks
                         WHERE locktype = 'relation' AND pid = $1 AND NOT granted
                           AND relation = 'platform.number_counter_state'::regclass
                     ) AND pg_backend_pid() = ANY(pg_blocking_pids($1))",
                )
                .bind(reset_pid)
                .fetch_one(&mut *writer)
                .await?
                {
                    return Ok::<_, sqlx::Error>(());
                }
                tokio::task::yield_now().await;
            }
        }) => result??,
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        assert_eq!(issue(&mut writer, &id_text, "g").await?, 1);
        assert_eq!(assign(&mut writer, "during-reset").await?, 2);
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    writer.commit().await?;
    reset.await?;

    let mut after = begin(&mut guest, &principal).await?;
    assert_eq!(issue(&mut after, &id_text, "s").await?, 1);
    assert_eq!(issue(&mut after, &id_text, "g").await?, 1);
    assert_eq!(assign(&mut after, "new-customer").await?, 1);
    assert_eq!(assign(&mut after, "another-customer").await?, 2);
    assert_eq!(assign(&mut after, "during-reset").await?, 3);
    after.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn numbering_move_waits_for_legacy_writer_and_preserves_guest_sql() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let name = "numbering_move";
    let url = database::bootstrap_project(&postgres, name).await?;
    let mut owner = connect(url.as_str()).await?;
    let owner_login = wamn_postgres::migration_scope::require_project_login(&mut owner).await?;
    // The numbered schema is the schema the previous version installed.
    apply_project_migrations(&mut owner, PROJECT_MIGRATIONS).await?;
    sqlx::raw_sql(
        "GRANT USAGE ON SCHEMA platform TO wamn_app;
         GRANT SELECT ON platform.number_counter TO wamn_app;
         GRANT EXECUTE ON FUNCTION platform.bump_counter(uuid, text, text) TO wamn_app;",
    )
    .execute(&mut owner)
    .await?;
    let principal =
        wamn_test_infrastructure::identity::platform_principal_id(&mut owner, "wamn:provisioning")
            .await?;
    let mut seed =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut owner).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO platform.number_sequence (app, name, pattern)
         VALUES ($1, 'orders', 'PO-{seq:n}') RETURNING id",
    )
    .bind(APP)
    .fetch_one(&mut *seed)
    .await?;
    seed.commit().await?;
    let id = id.to_string();

    let login = postgres.database_url(
        name,
        WorkloadRoleFamily::App.login_name(),
        database::PASSWORD,
    )?;
    let mut old_guest = connect(login.as_str()).await?;
    let mut observer = database::observer(&postgres, name).await?;
    let mut active = begin(&mut old_guest, &principal).await?;
    let writer: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *active)
        .await?;
    assert_eq!(issue(&mut active, &id, "n").await?, 1);
    let legacy_peek = async |transaction: &mut Transaction<'_, Postgres>| -> anyhow::Result<i64> {
        let next: i64 = sqlx::query_scalar(LEGACY_PEEK)
            .bind(&id)
            .bind("n")
            .bind("")
            .fetch_one(&mut **transaction)
            .await?;
        Ok(next - 1)
    };
    assert_eq!(legacy_peek(&mut active).await?, 1);

    let installer: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut owner)
        .await?;
    let sequence_relation: sqlx::postgres::types::Oid =
        sqlx::query_scalar("SELECT 'platform.number_sequence'::regclass::oid")
            .fetch_one(&mut observer)
            .await?;
    sqlx::query("SET default_transaction_isolation TO 'repeatable read'")
        .execute(&mut owner)
        .await?;
    // The numbered migrations are already installed. Start at the stage that
    // moves the counters so identity setup cannot block on the same writer.
    let install = apply_project_grants(&mut owner, name, &owner_login);
    tokio::pin!(install);
    tokio::select! {
        result = &mut install => {
            result?;
            anyhow::bail!("project setup completed with a legacy writer still active");
        }
        result = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (
                         SELECT FROM pg_locks
                         WHERE locktype = 'relation' AND relation = $3 AND pid = $2
                           AND mode = 'AccessExclusiveLock' AND NOT granted
                     ) AND $1 = ANY(pg_blocking_pids($2))",
                )
                    .bind(writer)
                    .bind(installer)
                    .bind(sequence_relation)
                    .fetch_one(&mut observer)
                    .await?
                {
                    return Ok::<_, sqlx::Error>(());
                }
                tokio::task::yield_now().await;
            }
        }) => result??,
    }
    active.commit().await?;
    install.await?;

    // Reuse the connection and the statements it prepared on the old schema.
    let mut active = begin(&mut old_guest, &principal).await?;
    assert_eq!(legacy_peek(&mut active).await?, 1);
    assert_eq!(issue(&mut active, &id, "n").await?, 2);
    assert_eq!(legacy_peek(&mut active).await?, 2);
    active.rollback().await?;

    let mut owner = connect(url.as_str()).await?;
    install_project(&mut owner, name).await?;
    let mut active = begin(&mut old_guest, &principal).await?;
    assert_eq!(legacy_peek(&mut active).await?, 2);
    assert_eq!(issue(&mut active, &id, "n").await?, 3);
    active.commit().await?;
    Ok(())
}
