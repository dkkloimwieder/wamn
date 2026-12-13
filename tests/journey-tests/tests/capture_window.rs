//! Follow one live reader across the migration, publication update and deploy return.

mod common;

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use async_nats::jetstream::consumer::pull;
use common::host::FIXTURE;
use common::nats::{NATS_DEADLINE, capture_stream};
use common::request::{until, until_with_interval};
use common::{App, Env, run};
use futures_util::{FutureExt as _, StreamExt as _};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use wamn_event::{Op, SourceEvent};
use wamn_registry::name;

const HOLD: &str =
    "CREATE FUNCTION public.hold_publication() RETURNS event_trigger LANGUAGE plpgsql
    AS $$ BEGIN
        PERFORM pg_advisory_xact_lock(hashtextextended('capture_window', 0));
    END $$;
    CREATE EVENT TRIGGER hold_publication ON ddl_command_start
    WHEN TAG IN ('ALTER PUBLICATION', 'CREATE PUBLICATION')
    EXECUTE FUNCTION public.hold_publication()";
const CLEANUP: &str = "DROP EVENT TRIGGER IF EXISTS hold_publication;
    DROP FUNCTION IF EXISTS public.hold_publication()";
const DEADLINE: Duration = Duration::from_mins(5);

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_INSTALLED_DIGEST_A_SOURCE, env:WAMN_INSTALLED_DIGEST_B_SOURCE",
    async fn capture_window() -> anyhow::Result<()> {
        let a = prepared("WAMN_INSTALLED_DIGEST_A_SOURCE")?;
        let b = prepared("WAMN_INSTALLED_DIGEST_B_SOURCE")?;
        let app = App::prepare(&a, FIXTURE).await?;
        let env = &app.env;
        let mut publish = env.org.command().await?;
        publish.arg("publish").arg(wamn_build_output::output_root(&b));
        let digest = run(publish).await?;
        let mut deploy = env.org.command().await?;
        deploy.args(["deploy", "--release", digest.trim(), "--app", FIXTURE, "--env"]).arg(&env.file);

        let triple = &env.triple;
        let mut system = env.org.cluster.observe_system().await?;
        let instance = wamn_env::registry::deployment::instance_suffix(&mut system.connection, triple)
            .await?.context("active project instance")?;
        let capture = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
        let mut project = env.observe().await?;
        let db = &mut project.connection;
        // Consume every subject so the stream's last sequence is reachable.
        let (_forward, stream, mut messages) = capture_stream(env, String::new()).await?;
        let mut events = HashSet::new();
        let mut observe = async |db: &mut PgConnection, code: &str| -> anyhow::Result<Position> {
            let id = uuid::Uuid::now_v7().to_string();
            app.routes.create(&id, &id, &id, code).await
                .map_err(|_| anyhow::anyhow!("widget write failed"))?;
            let (mut sequence, commit) = tokio::time::timeout(NATS_DEADLINE, async {
                loop {
                    let (sequence, marker) = read_event(&mut messages, &mut events, &id).await?;
                    if let Some(commit) = marker {
                        return anyhow::Ok((sequence, commit));
                    }
                }
            }).await.context("waiting for the widget event")??;
            let marker = format!("{:X}/{:X}", commit >> 32, commit & 0xffff_ffff);
            let confirmed = position(env, db, &mut system.connection, &capture, &marker).await?;
            // The reader confirms commits in order, but an earlier insert can arrive after the widget.
            let last = stream.get_info().await?.state.last_sequence;
            tokio::time::timeout(NATS_DEADLINE, async {
                while sequence < last {
                    (sequence, _) = read_event(&mut messages, &mut events, &id).await?;
                }
                anyhow::Ok(())
            }).await.context("reading through the confirmed stream sequence")??;
            Ok(confirmed)
        };
        // Mark the logical slot that shares its name with the project publication.
        common::inject_project_fault(env,
            "SELECT pg_stat_reset_replication_slot(slot_name) FROM pg_replication_slots
             WHERE database = current_database() AND slot_type = 'logical'
               AND slot_name IN (SELECT pubname FROM pg_publication)")
            .await.map_err(|_| anyhow::anyhow!("reset replication statistics failed"))?;
        let before = observe(db, "standard").await?;
        ensure!(!exists(db).await?, "the new table already exists");

        // The observer holds a session lock across reads. Only publication DDL waits
        // for it, without polling a marker through a transaction snapshot.
        sqlx::query("SELECT pg_advisory_lock(hashtextextended('capture_window', 0))")
            .execute(&mut *db).await?;
        let deploy = run(deploy);
        tokio::pin!(deploy);
        let held = std::panic::AssertUnwindSafe(async {
            common::inject_project_fault(env, HOLD).await?;
            tokio::select! {
                biased;
                result = &mut deploy => {
                    result?;
                    anyhow::bail!("deploy returned before the held writes committed")
                }
                result = held_writes(env, db, &capture) => result,
            }
        }).catch_unwind().await;
        let released = sqlx::query("SELECT pg_advisory_unlock(hashtextextended('capture_window', 0))")
            .execute(&mut *db).await;
        tokio::time::timeout(DEADLINE, async {
            while common::inject_project_fault(env, CLEANUP).await.is_err() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }).await.context("remove the publication trigger and function")?;
        released?;
        let (migration, held, evidence) = held.unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        deploy.await?;

        ensure!(published(db, &capture).await?, "deploy returned without publication membership");
        let after_deploy = write_entries(env, db).await?;
        let after = observe(db, "priority").await?;
        let case = |writes: &HashSet<String>| {
            let found = writes.intersection(&events).count();
            json!({"writes": writes.len(), "events_found": found,
                "result": if found == 0 { "no event" } else { "event found" },
                "before": before, "after": after})
        };
        let report = serde_json::to_string_pretty(&json!({
            "1_after_deploy": case(&after_deploy),
            "2_before_publication": case(&held),
            "2_commit_evidence": evidence,
            "3_migration": case(&migration),
        }))?;
        println!("{report}");
        if let Some(root) = std::env::var_os("WAMN_RESULTS").filter(|p| !p.is_empty()) {
            std::fs::write(PathBuf::from(root).join("capture_window.json"), report)?;
        }
        ensure!(after_deploy.is_subset(&events), "missing post-deploy insert event");
        ensure!(before.identity == after.identity, "capture identity changed");
        ensure!(after.confirmed_flush_lsn > before.confirmed_flush_lsn, "confirmed position did not advance");
        Ok(())
    }
}

fn prepared(export: &str) -> anyhow::Result<PathBuf> {
    let source =
        PathBuf::from(std::env::var_os(export).with_context(|| format!("missing {export}"))?);
    wamn_build_output::fingerprint::read(&wamn_build_output::output_root(&source))?;
    Ok(source)
}

async fn exists(db: &mut PgConnection) -> anyhow::Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT to_regclass('inventory.entry') IS NOT NULL")
            .fetch_one(db)
            .await?,
    )
}

async fn published(db: &mut PgConnection, capture: &str) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM pg_publication_tables
        WHERE pubname = $1 AND schemaname = 'inventory' AND tablename = 'entry')",
    )
    .bind(capture)
    .fetch_one(db)
    .await?)
}

async fn entries(db: &mut PgConnection) -> anyhow::Result<HashSet<String>> {
    Ok(sqlx::query_scalar("SELECT id::text FROM inventory.entry")
        .fetch_all(db)
        .await?
        .into_iter()
        .collect())
}

// The fixture declares no operations for digest_entry. Use the existing primary's
// postgres login for INSERT only. The observer reads the committed IDs.
async fn write_entries(env: &Env, db: &mut PgConnection) -> anyhow::Result<HashSet<String>> {
    let before = entries(db).await?;
    common::inject_project_fault(
        env,
        "INSERT INTO inventory.entry (id) VALUES (uuidv7()), (uuidv7())",
    )
    .await
    .map_err(|_| anyhow::anyhow!("insert into inventory.entry failed"))?;
    let mut inserted = entries(db).await?;
    inserted.retain(|id| !before.contains(id));
    ensure!(inserted.len() == 2, "the two inserts did not commit");
    Ok(inserted)
}

async fn held_writes(
    env: &Env,
    db: &mut PgConnection,
    capture: &str,
) -> anyhow::Result<(HashSet<String>, HashSet<String>, Value)> {
    until_with_interval(
        DEADLINE,
        Duration::from_millis(50),
        "migration commits",
        async || Ok(exists(db).await?.then_some(())),
    )
    .await?;
    let migration = entries(db).await?;
    ensure!(
        migration.len() == 1,
        "expected one committed migration insert"
    );
    let wal = "SELECT pg_current_wal_insert_lsn()::text";
    let start: String = sqlx::query_scalar(wal).fetch_one(&mut *db).await?;
    ensure!(
        !published(db, capture).await?,
        "table published before held writes"
    );
    let held = write_entries(env, db).await?;
    let end: String = sqlx::query_scalar(wal).fetch_one(&mut *db).await?;
    ensure!(
        !published(db, capture).await?,
        "table published during held writes"
    );
    Ok((
        migration,
        held,
        json!({"wal_after_migration": start, "wal_after_writes": end,
        "published_before_writes": false, "published_after_commit": false}),
    ))
}

async fn read_event(
    messages: &mut pull::Stream,
    events: &mut HashSet<String>,
    marker: &str,
) -> anyhow::Result<(u64, Option<u64>)> {
    let message = messages.next().await.context("event stream ended")??;
    let sequence = message
        .info()
        .map_err(|_| anyhow::anyhow!("missing stream sequence"))?
        .stream_sequence;
    let SourceEvent::Cdc(event) = SourceEvent::decode(&message.payload)
        .map_err(|_| anyhow::anyhow!("invalid capture event"))?;
    if event.op == Op::Insert
        && let Some(id) = event
            .new
            .as_ref()
            .and_then(|row| row.get("id"))
            .and_then(Value::as_str)
    {
        if event.entity == "widget" && id == marker {
            return Ok((sequence, Some(event.identity.commit_lsn)));
        }
        if event.entity == "digest_entry" {
            events.insert(id.to_owned());
        }
    }
    Ok((sequence, None))
}

#[derive(Serialize)]
struct Position {
    identity: Value,
    wal_sender: Value,
    confirmed_flush_lsn: i64,
}

async fn position(
    env: &Env,
    db: &mut PgConnection,
    system: &mut PgConnection,
    capture: &str,
    marker: &str,
) -> anyhow::Result<Position> {
    let triple = &env.triple;
    let registration: String = sqlx::query_scalar(
        "SELECT r.created_at::text FROM registry.event_reader r
         WHERE org = $1 AND project = $2 AND env = $3 AND NOT EXISTS
         (SELECT FROM registry.capture_gap g WHERE (g.org,g.project,g.env) = (r.org,r.project,r.env))")
        .bind(triple.org.as_str()).bind(triple.project.as_str()).bind(triple.env.as_str())
        .fetch_optional(system).await?.context("missing reader registration or recorded capture gap")?;
    let (reset, pid, started, publication, confirmed) =
        until(DEADLINE, "reader confirms marker", async || {
            Ok(sqlx::query_as::<_, (String, Option<i32>, Option<String>, i64, i64)>(
                "SELECT stats.stats_reset::text, s.active_pid, a.backend_start::text, p.oid::bigint,
                    (s.confirmed_flush_lsn - '0/0'::pg_lsn)::bigint
             FROM pg_replication_slots s JOIN pg_stat_replication_slots stats USING (slot_name)
             LEFT JOIN pg_stat_activity a ON a.pid = s.active_pid
             JOIN pg_publication p ON p.pubname = s.slot_name
             WHERE s.slot_name = $1 AND s.database = current_database()
               AND s.confirmed_flush_lsn > $2::text::pg_lsn AND s.invalidation_reason IS NULL",
            )
            .bind(capture)
            .bind(marker)
            .fetch_optional(&mut *db)
            .await?)
        })
        .await?;
    Ok(Position {
        identity: json!({"slot_name": capture, "stats_reset": reset,
        "publication_oid": publication, "reader_created_at": registration}),
        wal_sender: json!({"active_pid": pid, "backend_start": started}),
        confirmed_flush_lsn: confirmed,
    })
}
