//! Run the control reader against the packaged DuckDB CLI.

#[path = "common/duckdb.rs"]
mod duckdb;

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
    process::{Command, Stdio},
};

use anyhow::{Context as _, Result, ensure};
use duckdb::{archive, event, fixture, full, query};
use serde_json::{Value, json};
use wamn_control::log_read::{Incomplete, Outcome, Query, Reader, Refusal};

fn rows(outcome: Outcome) -> Result<Vec<Value>> {
    match outcome {
        Outcome::Rows(rows) => Ok(rows),
        other => anyhow::bail!("{other:?}"),
    }
}

fn check_event(result: &[Value], expected: &Value) -> Result<()> {
    let [row] = result else {
        anyhow::bail!("expected only the selected event")
    };
    for (field, value) in expected.as_object().unwrap() {
        ensure!(row.get(field) == Some(value), "changed field {field}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn preserves_full_connection_event() -> Result<()> {
    let (dir, settings) = fixture()?;
    let (expected, q) = full()?;
    let file = archive(&dir, std::slice::from_ref(&expected))?;
    let result = rows(
        Reader::new(settings)
            .read(&dir.path().join("work"), &q, &[file])
            .await,
    )?;
    check_event(&result, &expected)
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn preserves_text_and_filters_exact_scope() -> Result<()> {
    let (dir, settings) = fixture()?;
    let mut q = query();
    q.app = "' OR 1=1 --";
    q.connection_id = Some("example");
    q.run = Some("true");
    q.trace_id = Some("null");
    let mut expected = event();
    expected["app"] = json!(q.app);
    let mut others = Vec::new();
    for key in [
        "audience",
        "org",
        "env",
        "project",
        "app",
        "run",
        "trace_id",
        "connection_id",
    ] {
        let mut row = event();
        row["app"] = json!(q.app);
        row[key] = json!("other");
        others.push(row);
    }
    others.push(expected);
    let file = archive(&dir, &others)?;
    let expected = others.last().unwrap();
    let result = rows(
        Reader::new(settings)
            .read(&dir.path().join("work"), &q, &[file])
            .await,
    )?;
    check_event(&result, expected)
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn applies_age_and_threshold_then_deduplicates_before_limit() -> Result<()> {
    let (dir, settings) = fixture()?;
    let mut events = vec![event()];
    for (time, level) in [
        ("2026-12-18", "error"),
        ("2026-12-17", "debug"),
        ("2026-12-04", "info"),
        ("2026-12-04", "info"),
        ("2026-12-03", "info"),
        ("2026-11-17", "warn"),
        ("2026-11-01", "error"),
        ("2026-10-31", "error"),
    ] {
        let mut row = event();
        row["time"] = json!(format!("{time}T00:00:00Z"));
        row["severity"] = json!(level);
        row["event_id"] = Value::Null;
        events.push(row);
    }
    let files = [archive(&dir, &events)?, archive(&dir, &events[..1])?];
    let reader = Reader::new(settings);
    let work = dir.path().join("work");
    let result = rows(reader.read(&work, &query(), &files).await)?;
    ensure!(
        result
            .iter()
            .map(|row| &row["time"])
            .eq([0, 3, 4, 7].map(|i| &events[i]["time"]))
    );
    let q = Query {
        row_limit: 2,
        ..query()
    };
    let files = [archive(&dir, &events)?, archive(&dir, &events[..1])?];
    let limited = rows(reader.read(&work, &q, &files).await)?;
    ensure!(limited == result[..2]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn refuses_bad_objects_and_bounds_output() -> Result<()> {
    let (dir, mut settings) = fixture()?;
    let work = dir.path().join("work");
    settings.response_bytes = 1024;
    let reader = Reader::new(settings);
    let mut bad = event();
    bad["time"] = json!("invalid");
    let files = [archive(&dir, &[event()])?, archive(&dir, &[bad])?];
    assert_eq!(
        reader.read(&work, &query(), &files).await,
        Outcome::Refused(Refusal::UnreadableObject)
    );
    let file = archive(&dir, &[event(), json!({})])?;
    assert_eq!(
        reader.read(&work, &query(), &[file]).await,
        Outcome::Refused(Refusal::UnreadableObject)
    );
    let mut large = event();
    large["message"] = Value::String("x".repeat(128 << 10));
    large["time"] = json!("2026-12-15T00:00:00Z");
    let file = archive(&dir, &[event(), large])?;
    let outcome = reader.read(&work, &query(), &[file]).await;
    ensure!(
        matches!(outcome, Outcome::Incomplete(ref kept, Incomplete::ResponseLimit) if kept.len() == 1),
        "{outcome:?}"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
#[ignore = "requires: docker"]
async fn busy_until_deadline_reaps_the_child() -> Result<()> {
    let (dir, mut settings) = fixture()?;
    let work = dir.path().join("work");
    let real = std::mem::replace(&mut settings.script, dir.path().join("blocked.sql"));

    ensure!(
        Command::new("mkfifo")
            .arg(&settings.script)
            .status()?
            .success()
    );
    let deadline = settings.deadline;
    let reader = Reader::new(settings);
    let q = query();
    let files = [archive(&dir, &[event()])?];
    let next = [archive(&dir, &[event()])?];
    let first = reader.read(&work, &q, &files);
    tokio::pin!(first);
    tokio::select! {
        biased;
        result = &mut first => anyhow::bail!("{result:?}"),
        () = tokio::task::yield_now() => {}
    }
    let binary = dir.path().join("duckdb");
    let process = fs::read_dir("/proc")?
        .flatten()
        .find(|p| fs::read_link(p.path().join("exe")).as_ref().ok() == Some(&binary))
        .context("missing DuckDB process")?;
    let request = fs::read_link(process.path().join("cwd"))?;
    ensure!(
        request.starts_with(&work) && request.metadata()?.permissions().mode() & 0o777 == 0o700
    );
    assert_eq!(
        reader.read(&work, &q, &next).await,
        Outcome::Refused(Refusal::Busy)
    );
    tokio::time::advance(deadline).await;
    assert_eq!(first.await, Outcome::Refused(Refusal::Deadline));
    ensure!(!process.path().exists() && !request.exists());
    tokio::time::resume();
    let script = dir.path().join("blocked.sql");
    fs::remove_file(&script)?;
    fs::copy(real, script)?;
    ensure!(!rows(reader.read(&work, &q, &next).await)?.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn denies_external_reads_including_symlinks() -> Result<()> {
    let (dir, settings) = fixture()?;
    let work = dir.path().join("work");
    let data = work.join("data");
    fs::create_dir(&data)?;
    fs::rename(archive(&dir, &[event()])?, data.join("0.jsonl.gz"))?;
    let retention: BTreeMap<_, _> = query()
        .retention
        .into_iter()
        .map(|(level, days)| (level.as_str(), days))
        .collect();
    fs::write(
        work.join("params.json"),
        serde_json::to_vec(&json!({
            "memory":"512MiB", "threads":2, "spill":"1GiB", "row_limit":1,
            "severities":["info"], "retention":retention
        }))?,
    )?;
    for statement in [
        "SELECT * FROM read_text('/etc/passwd')",
        "SELECT * FROM read_text('http://example.invalid')",
    ] {
        let output = Command::new(&settings.binary)
            .current_dir(&work)
            .env_clear()
            .args([
                "-no-init",
                "-batch",
                "-bail",
                "-no-stdin",
                "-no-agent",
                "-jsonlines",
                "-f",
            ])
            .arg(&settings.script)
            .args(["-c", statement])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .output()?;
        ensure!(!output.status.success());
        let error: Value = serde_json::from_slice(&output.stderr)?;
        ensure!(error["exception_type"] == "Permission");
    }
    let link = dir.path().join("link");
    symlink(archive(&dir, &[event()])?, &link)?;
    assert_eq!(
        Reader::new(settings).read(&work, &query(), &[link]).await,
        Outcome::Refused(Refusal::UnreadableObject)
    );
    Ok(())
}
