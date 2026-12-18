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
use duckdb::{ORG, archive, event, fixture, full, query};
use serde_json::{Value, json};
use wamn_control::log_read::{Incomplete, LOG_READ_DIR, Outcome, Query, Reader, Refusal};
use wamn_log_event::Severity;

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
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn preserves_full_connection_event() -> Result<()> {
    let (dir, settings) = fixture()?;
    let (expected, q) = full()?;
    let file = archive(&dir, std::slice::from_ref(&expected))?;
    let result = rows(
        Reader::new(settings)
            .read(&dir.path().join("work"), &q, ORG, &[file])
            .await,
    )?;
    check_event(&result, &expected)
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn preserves_text_and_filters_exact_scope() -> Result<()> {
    let (dir, settings) = fixture()?;
    let mut q = query();
    q.app = "' OR 1=1 --";
    q.connection_id = Some("example");
    q.run = Some("true");
    q.trace_id = Some("null");
    let mut expected = event();
    expected["app"] = json!(q.app);
    let mut platform = event();
    platform["app"] = json!(q.app);
    platform["audience"] = json!("platform");
    let mut others = vec![platform];
    for key in [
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
    expected["bytes"] = json!(42);
    others.push(expected);
    let file = archive(&dir, &others)?;
    let mut expected = others.pop().unwrap();
    expected.as_object_mut().unwrap().remove("bytes");
    let result = rows(
        Reader::new(settings)
            .read(&dir.path().join("work"), &q, ORG, &[file])
            .await,
    )?;
    check_event(&result, &expected)?;
    ensure!(result[0].get("bytes").is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn applies_age_and_threshold_then_deduplicates_before_limit() -> Result<()> {
    let (dir, settings) = fixture()?;
    let mut newest = event();
    newest["event_id"] = json!("newest");
    let mut events = vec![newest];
    for (time, level, id) in [
        ("2026-12-18", "error", "end"),
        ("2026-12-17", "debug", "below"),
        ("2026-12-04", "info", "c"),
        ("2026-12-04", "info", "a"),
        ("2026-12-04", "info", "b"),
        ("2026-12-03", "info", "old-info"),
        ("2026-11-17", "warn", "old-warn"),
        ("2026-11-01", "error", "start"),
        ("2026-10-31", "error", "before"),
    ] {
        let mut row = event();
        row["time"] = json!(format!("{time}T00:00:00Z"));
        row["severity"] = json!(level);
        row["event_id"] = json!(id);
        events.push(row);
    }
    let files = [archive(&dir, &events)?, archive(&dir, &events[..1])?];
    let reader = Reader::new(settings);
    let work = dir.path().join("work");
    let result = rows(reader.read(&work, &query(), ORG, &files).await)?;
    ensure!(
        result
            .iter()
            .map(|row| row["event_id"].as_str().unwrap())
            .eq(["newest", "a", "b", "c", "start"])
    );
    let q = Query {
        row_limit: 3,
        ..query()
    };
    for _ in 0..2 {
        let files = [archive(&dir, &events)?, archive(&dir, &events[..1])?];
        let limited = rows(reader.read(&work, &q, ORG, &files).await)?;
        ensure!(limited == result[..3]);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn refuses_invalid_events_outside_the_requested_scope() -> Result<()> {
    let (dir, settings) = fixture()?;
    let reader = Reader::new(settings);
    let work = dir.path().join("work");
    let q = query();
    for (field, replacement) in [
        ("severity", Some(json!("unknown"))),
        ("schema_version", Some(json!(2))),
        ("message", None),
        ("event_id", None),
        ("audience", Some(json!("unknown"))),
        ("app", None),
    ] {
        let mut invalid = event();
        invalid["org"] = json!("other");
        if let Some(value) = replacement {
            invalid[field] = value;
        } else {
            invalid.as_object_mut().unwrap().remove(field);
        }
        let file = archive(&dir, &[event(), invalid, event()])?;
        assert_eq!(
            reader.read(&work, &q, ORG, &[file]).await,
            Outcome::Refused(Refusal::UnreadableObject),
            "invalid {field}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn reaps_child_and_releases_reader_after_resource_limit() -> Result<()> {
    let (dir, mut settings) = fixture()?;
    let work = dir.path().join("work");
    settings.binary = dir.path().join("record-pid");
    fs::write(
        &settings.binary,
        "#!/bin/sh\necho $$ > ../../../pid\nexec ../../../duckdb \"$@\"\n",
    )?;
    fs::set_permissions(&settings.binary, fs::Permissions::from_mode(0o700))?;
    let mut reader = Reader::new(settings);
    let memory = std::mem::replace(&mut reader.settings.memory_mib, 1);
    let (row, q) = full()?;
    let file = archive(&dir, std::slice::from_ref(&row))?;
    assert_eq!(
        reader.read(&work, &q, ORG, &[file]).await,
        Outcome::Refused(Refusal::ResourceLimit)
    );
    let pid: u32 = serde_json::from_slice(&fs::read(dir.path().join("pid"))?)?;
    ensure!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    ensure!(fs::read_dir(work.join(LOG_READ_DIR))?.next().is_none());
    reader.settings.memory_mib = memory;
    let file = archive(&dir, &[row])?;
    ensure!(!rows(reader.read(&work, &q, ORG, &[file]).await)?.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
async fn refuses_bad_objects_and_bounds_output() -> Result<()> {
    let (dir, mut settings) = fixture()?;
    let work = dir.path().join("work");
    settings.response_bytes = 1024;
    let reader = Reader::new(settings);
    let mut bad = event();
    bad["time"] = json!("invalid");
    let files = [archive(&dir, &[event()])?, archive(&dir, &[bad])?];
    assert_eq!(
        reader.read(&work, &query(), ORG, &files).await,
        Outcome::Refused(Refusal::UnreadableObject)
    );
    let file = archive(&dir, &[event(), json!({})])?;
    assert_eq!(
        reader.read(&work, &query(), ORG, &[file]).await,
        Outcome::Refused(Refusal::UnreadableObject)
    );
    let mut large = event();
    large["message"] = Value::String("x".repeat(128 << 10));
    large["time"] = json!("2026-12-15T00:00:00Z");
    let file = archive(&dir, &[event(), large])?;
    let outcome = reader.read(&work, &query(), ORG, &[file]).await;
    ensure!(
        matches!(outcome, Outcome::Incomplete(ref kept, Incomplete::ResponseLimit) if kept.len() == 1),
        "{outcome:?}"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
#[ignore = "requires: docker, bin:docker, bin:gzip, bin:mkfifo"]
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
    let first = reader.read(&work, &q, ORG, &files);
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
        request.starts_with(work.join(LOG_READ_DIR))
            && request.metadata()?.permissions().mode() & 0o777 == 0o700
    );
    assert_eq!(
        reader.read(&work, &q, ORG, &next).await,
        Outcome::Refused(Refusal::Busy)
    );
    tokio::time::advance(deadline).await;
    assert_eq!(first.await, Outcome::Refused(Refusal::Deadline));
    ensure!(!process.path().exists() && !request.exists());
    tokio::time::resume();
    let script = dir.path().join("blocked.sql");
    fs::remove_file(&script)?;
    fs::copy(real, script)?;
    ensure!(!rows(reader.read(&work, &q, ORG, &next).await)?.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:docker, bin:gzip"]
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
            "severities":["info"], "all_severities":Severity::ALL.map(Severity::as_str),
            "retention":retention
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
        Reader::new(settings)
            .read(&work, &query(), ORG, &[link])
            .await,
        Outcome::Refused(Refusal::UnreadableObject)
    );
    Ok(())
}
