//! Collector files and the pinned DuckDB CLI shared by reader tests and measurements.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    str::FromStr as _,
    sync::mpsc,
};

use anyhow::{Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;
use tracing_subscriber::layer::SubscriberExt as _;
use uuid::Uuid;
use wamn_control::log_read::{Query, Settings};
use wamn_log_event::{Audience, Body, Connection, JsonLayer, LogContext, Origin, Severity, emit};

pub const ORG: &str = "alpha";

fn extract(binary: &Path) -> Result<()> {
    let image = include_str!("../../../../deploy/duckdb-image").trim();
    let name = Uuid::new_v4().to_string();
    ensure!(
        Command::new("docker")
            .args(["create", "--name", &name, image])
            .stdout(Stdio::null())
            .status()?
            .success()
    );
    let copied = Command::new("docker")
        .args(["cp", &format!("{name}:/duckdb")])
        .arg(binary)
        .status();
    ensure!(
        Command::new("docker")
            .args(["rm", &name])
            .stdout(Stdio::null())
            .status()?
            .success()
    );
    ensure!(copied?.success());
    Ok(())
}

pub fn fixture() -> Result<(TempDir, Settings)> {
    let dir = tempfile::tempdir()?;
    let binary = dir.path().join("duckdb");
    extract(&binary)?;
    fs::create_dir(dir.path().join("work"))?;
    Ok((
        dir,
        Settings {
            binary,
            script: Path::new(env!("CARGO_MANIFEST_DIR")).join("log_read.sql"),
            ..Settings::default()
        },
    ))
}

fn retention() -> BTreeMap<Severity, u32> {
    include_str!("../../../../deploy/charts/logs/files/retention")
        .lines()
        .map(|line| {
            let (severity, days) = line.split_once(' ').unwrap();
            (Severity::from_str(severity).unwrap(), days.parse().unwrap())
        })
        .collect()
}

pub fn query() -> Query<'static> {
    Query {
        env: "dev",
        project: "demo",
        app: "client",
        start: "2026-11-01T00:00:00Z".parse().unwrap(),
        end: "2026-12-18T00:00:00Z".parse().unwrap(),
        now: "2026-12-18T00:00:00Z".parse().unwrap(),
        lowest: Severity::Info,
        connection_id: None,
        run: None,
        trace_id: None,
        retention: retention(),
        row_limit: 1000,
    }
}

pub fn event() -> Value {
    json!({
        "schema_version":1, "cluster":"local", "namespace":"dev", "pod":"host-1",
        "container":"host", "event_id":Uuid::new_v4().to_string(),
        "time":"2026-12-17T02:03:04.123456789Z", "service":"host", "severity":"info",
        "message":"2026-12-17", "origin":"guest", "audience":"application",
        "org":ORG, "env":"dev", "project":"demo", "app":"client",
        "component":"api", "workload":"worker", "package":"007", "digest":"00012.50",
        "operation":"call", "run":"true", "trace_id":"null", "span_id":"false",
        "connection_id":"example", "request_body":"", "response_body":"café ☕",
        "fields_json":r#"{"detail":"text"}"#, "truncated":["message"]
    })
}

pub fn full() -> Result<(Value, Query<'static>)> {
    let (sender, lines) = mpsc::channel();
    let layer = JsonLayer {
        service: "host",
        writer: move |line: Vec<u8>| sender.send(line).unwrap(),
    };
    let _subscriber = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    let request = vec![1; 1 << 20];
    let response = vec![2; 1 << 20];
    let mut q = query();
    let app = LogContext {
        audience: Audience::Application,
        origin: Origin::Guest,
        org: Some(ORG),
        env: Some(q.env),
        project: Some(q.project),
        app: Some(q.app),
        connection: Some(Connection {
            connection_id: Some("example"),
            log_payload: true,
            request_body: Body::Complete(&request),
            response_body: Body::Complete(&response),
        }),
        ..Default::default()
    };
    emit(
        Severity::Error,
        &app,
        "connection call",
        &serde_json::Map::new(),
    );
    let mut row: Value = serde_json::from_slice(&lines.try_recv()?)?;
    row["cluster"] = json!("local");
    row["namespace"] = json!("alpha--dev");
    row["pod"] = json!("hostgroup-h-alpha-dev-abc123-xyz");
    row["container"] = json!("host");
    let time: DateTime<Utc> = row["time"].as_str().unwrap().parse()?;
    q.start = time;
    q.end = time + TimeDelta::seconds(1);
    q.now = q.end;
    Ok((row, q))
}

pub fn archive(dir: &TempDir, events: &[Value]) -> Result<PathBuf> {
    let path = dir.path().join(Uuid::new_v4().to_string());
    let mut gzip = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(File::create(&path)?)
        .spawn()?;
    let mut input = std::io::BufWriter::new(gzip.stdin.take().unwrap());
    for row in events {
        serde_json::to_writer(&mut input, row)?;
        input.write_all(b"\n")?;
    }
    input.flush()?;
    drop(input);
    ensure!(gzip.wait()?.success());
    Ok(path)
}
