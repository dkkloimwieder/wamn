use std::time::Duration;

use chrono::Timelike as _;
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

async fn create_sequences(
    project: &database::Project,
    sequences: &[(&str, &str)],
) -> anyhow::Result<()> {
    let owner = project.login_url(WorkloadRoleFamily::Migration.login_name())?;
    let lock = LifecycleLock::open(
        DatabaseConnection::Direct(owner.as_str()),
        &"acme".parse()?,
        &"dev".parse()?,
    )
    .await?;
    let app: wamn_registry::AppName = APP.parse()?;
    let defaults = sequences
        .iter()
        .map(|(name, pattern)| SequenceDefault {
            app: app.clone(),
            name: (*name).into(),
            pattern: (*pattern).into(),
        })
        .collect::<Vec<_>>();
    create_number_sequences(&lock, &defaults).await?;
    lock.release().await;
    Ok(())
}

async fn next(
    tx: &mut Transaction<'_, Postgres>,
    name: &str,
    keys: &str,
) -> Result<String, sqlx::Error> {
    sqlx::query_scalar("SELECT platform.next_number($1, $2::text::json)")
        .bind(name)
        .bind(keys)
        .fetch_one(&mut **tx)
        .await
}

async fn peek(
    tx: &mut Transaction<'_, Postgres>,
    name: &str,
    keys: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT platform.peek_number($1, $2::text::json)")
        .bind(name)
        .bind(keys)
        .fetch_one(&mut **tx)
        .await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn numbering_rollbacks_and_concurrent_issuance() -> anyhow::Result<()> {
    let project = database::project().await?;
    create_sequences(
        &project,
        &[("orders", "PO-{seq:n}"), ("lines", "L-{seq:n,gapless}")],
    )
    .await?;
    let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
    let mut one = connect(login.as_str()).await?;
    let mut two = connect(login.as_str()).await?;
    let mut admin = project.admin().await?;
    let principal =
        wamn_test_infrastructure::identity::platform_principal_id(&mut admin, "wamn:provisioning")
            .await?;

    let mut a = begin(&mut one, &principal).await?;
    assert_eq!(next(&mut a, "orders", "{}").await?, "PO-1");
    assert_eq!(next(&mut a, "lines", "{}").await?, "L-1");

    let mut b = begin(&mut two, &principal).await?;
    // A still owns its transaction and B must take a different number.
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), next(&mut b, "orders", "{}")).await??,
        "PO-2"
    );
    b.rollback().await?;
    a.rollback().await?;

    let mut a = begin(&mut one, &principal).await?;
    assert_eq!(peek(&mut a, "orders", "{}").await?.as_deref(), Some("PO-2"));
    assert_eq!(next(&mut a, "orders", "{}").await?, "PO-3");
    assert_eq!(next(&mut a, "lines", "{}").await?, "L-1");
    a.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn numbering_renders_patterns_and_preserves_refusals() -> anyhow::Result<()> {
    let project = database::project().await?;
    create_sequences(&project, &[
        ("padded", "{seq:n,02,hex,pad=é}-{seq:b,width=1}"),
        ("field", "{field:site}-{seq:a,per=customer,width=2}-{seq:b,reset=site}"),
        ("counter", "{seq:a,reset=z}-{seq:b,per=z}-{seq:z,per=site,width=2}"),
        ("date", "{date:YYYY}/{date:YY}/{date:MM}/{date:DD}/{date:WW}/{date:Q}-{seq:a,reset=date:YYYY}-{seq:b,per=date:YY}"),
        ("calendar", "{date:YYYY}-{date:YY}-{seq:n,reset=date:DD}"),
        ("week_key", "{date:YYYY}-{seq:n,reset=date:WW}"),
        ("literal", "fixed"),
        ("gapless", "{seq:n,gapless,width=2}"),
    ]).await?;
    let mut admin = project.admin().await?;
    let principal =
        wamn_test_infrastructure::identity::platform_principal_id(&mut admin, "wamn:provisioning")
            .await?;
    let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
    let mut guest = connect(login.as_str()).await?;
    for (name, keys, code) in [
        ("unknown", "{}", "42704"),
        ("field", "{}", "22023"),
        ("field", "[]", "22023"),
        ("field", r#"{"site":1,"customer":"A"}"#, "22023"),
        ("field", r#"{"site":"","customer":"A"}"#, "22023"),
        ("field", r#"{"site":"X","customer":null}"#, "22004"),
        (
            "field",
            r#"{"site":"X","site":"Y","customer":"A"}"#,
            "22023",
        ),
    ] {
        let mut tx = begin(&mut guest, &principal).await?;
        let error = next(&mut tx, name, keys)
            .await
            .expect_err("the numbering call must refuse the input");
        assert_eq!(
            error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref(),
            Some(code)
        );
        tx.rollback().await?;
    }

    let mut foreign = guest.begin().await?;
    bind_transaction_identity(&mut foreign, &principal, "", "shipping", None, None).await?;
    sqlx::query("SET LOCAL app.app = 'receiving'")
        .execute(&mut *foreign)
        .await?;
    let error = next(&mut foreign, "padded", "{}")
        .await
        .expect_err("the sequence belongs to another app");
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("42704")
    );
    foreign.rollback().await?;

    let mut tx = begin(&mut guest, &principal).await?;
    let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT transaction_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    // Put the session on a different calendar day from UTC.
    sqlx::query(if now.hour() < 10 {
        "SET LOCAL TIME ZONE 'Etc/GMT+12'"
    } else {
        "SET LOCAL TIME ZONE 'Pacific/Kiritimati'"
    })
    .execute(&mut *tx)
    .await?;
    let date = format!("{}/{}", now.format("%G/%g/%m/%d/%V"), now.format("%q"));
    let calendar = now.format("%Y-%y");
    let a = r#"{"site":"X","customer":"A"}"#;
    let b = r#"{"site":"Y","customer":"A"}"#;
    let x = r#"{"site":"X"}"#;
    let y = r#"{"site":"Y"}"#;
    for (name, keys, expected) in [
        ("padded", r#"{"unused":null}"#, "é1-1".into()),
        ("field", a, "X-01-1".into()),
        ("field", a, "X-01-2".into()),
        ("field", b, "Y-01-1".into()),
        ("field", r#"{"site":"X","customer":"B"}"#, "X-02-3".into()),
        ("counter", x, "1-1-01".into()),
        ("counter", x, "2-1-01".into()),
        ("counter", y, "1-2-02".into()),
        ("date", "{}", format!("{date}-1-1")),
        ("date", "{}", format!("{date}-2-1")),
        ("calendar", "{}", format!("{calendar}-1")),
        ("week_key", "{}", format!("{}-1", now.format("%G"))),
        ("literal", "{}", "fixed".into()),
        ("gapless", "{}", "01".into()),
    ] {
        assert_eq!(next(&mut tx, name, keys).await?, expected);
        assert_eq!(
            peek(&mut tx, name, keys).await?.as_deref(),
            Some(expected.as_str())
        );
    }
    for _ in 2..10 {
        next(&mut tx, "padded", "{}").await?;
    }
    assert_eq!(next(&mut tx, "padded", "{}").await?, "éA-10");
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn numbering_issues_one_number_per_inserted_row() -> anyhow::Result<()> {
    let project = database::project().await?;
    create_sequences(&project, &[("lines", "{field:site}-{seq:n,reset=site}")]).await?;
    let mut admin = project.admin().await?;
    let principal =
        wamn_test_infrastructure::identity::platform_principal_id(&mut admin, "wamn:provisioning")
            .await?;
    let login = project.login_url(WorkloadRoleFamily::App.login_name())?;
    let mut guest = connect(login.as_str()).await?;
    sqlx::raw_sql(
        "CREATE TABLE public.numbered_lines (number text PRIMARY KEY);
         GRANT INSERT, SELECT ON public.numbered_lines TO wamn_app",
    )
    .execute(&mut admin)
    .await?;
    let mut tx = begin(&mut guest, &principal).await?;
    let mut numbers: Vec<String> = sqlx::query_scalar(
        "INSERT INTO public.numbered_lines (number)
         SELECT platform.next_number('lines', json_build_object('site', site))
         FROM (VALUES ('A'), ('A'), ('B')) AS lines(site) RETURNING number",
    )
    .fetch_all(&mut *tx)
    .await?;
    numbers.sort_unstable();
    assert_eq!(numbers, ["A-1", "A-2", "B-1"]);
    tx.rollback().await?;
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
    let pattern = "PO-{seq:s}-{seq:g,gapless}-{seq:n,per=customer}";
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO platform.number_sequence (app, name, pattern, pattern_parts)
         VALUES ($1, 'orders', $2, $3) RETURNING id",
    )
    .bind(APP)
    .bind(pattern)
    .bind(wamn_number_pattern::postgres_parts(
        &wamn_number_pattern::parse(pattern)?,
    ))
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
    assert_eq!(
        peek(&mut active, "orders", "{}").await?.as_deref(),
        Some("PO-1")
    );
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
