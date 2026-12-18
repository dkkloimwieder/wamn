//! Check the stock collector's gzip files against the emitted JSON lines.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Permissions};
use std::io::Write;
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use futures_util::TryStreamExt;
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};
use serde_json::{Map, Value, json};
use testcontainers::{
    ImageExt,
    core::{AccessMode, Mount, WaitFor, wait::ExitWaitStrategy},
    runners::AsyncRunner,
};
use tokio::time::{sleep, timeout};
use tracing_subscriber::layer::SubscriberExt;
use wamn_log_event::{
    Audience, Body, Connection, FIELDS_LIMIT, JsonLayer, LogContext, Origin, Severity, emit,
};
use wamn_storage::{client::s3, store::ObjectPath};
use wamn_test_infrastructure::containers::{pinned_image, start_object_store};

fn batch(name: &str, message: &str) -> Vec<Vec<u8>> {
    let (sender, lines) = mpsc::channel();
    let layer = JsonLayer {
        service: "host",
        writer: move |line| sender.send(line).unwrap(),
    };
    tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
        let mut context = LogContext {
            audience: Audience::Application,
            org: Some("example"),
            env: Some("dev"),
            project: Some("demo"),
            app: Some("client"),
            ..Default::default()
        };
        if name == "A" {
            context.origin = Origin::Guest;
            emit(Severity::Info, &context, message, &Map::new());
            let fields =
                Map::from_iter([("detail".into(), Value::String("x".repeat(FIELDS_LIMIT)))]);
            emit(Severity::Info, &context, "details", &fields);
            return;
        }
        let _trace = (name == "B").then(|| {
            opentelemetry::Context::new()
                .with_remote_span_context(SpanContext::new(
                    TraceId::from(123),
                    SpanId::from(456),
                    TraceFlags::default(),
                    true,
                    TraceState::default(),
                ))
                .attach()
        });
        let (request, response) = match name {
            "B" => ("sent".into(), "received".into()),
            "D" => ("request".into(), "response".into()),
            "E" => (vec![1; 1 << 20], vec![2; 1 << 20]),
            _ => ("2026-12-17T10:00:00Z".into(), "10:00:00".into()),
        };
        context.connection = Some(Connection {
            connection_id: Some("example"),
            log_payload: true,
            request_body: Body::Complete(&request),
            response_body: Body::Complete(&response),
        });
        emit(Severity::Info, &context, message, &Map::new());
    });
    lines.try_iter().collect()
}

fn read_only(path: &Path, target: &str) -> Mount {
    Mount::bind_mount(path.to_str().unwrap(), target).with_access_mode(AccessMode::ReadOnly)
}

async fn duckdb(data: &Path, sql: &str) -> Result<Vec<Value>> {
    let db = pinned_image(include_str!("collector/duckdb-image").trim())?
        .with_entrypoint("/duckdb")
        .with_wait_for(WaitFor::exit(ExitWaitStrategy::new()))
        .with_cmd(["-batch", "-json", "-c", sql])
        .with_network("none")
        .with_user("0")
        .with_mount(read_only(data, "/data"))
        .start()
        .await?;
    ensure!(db.exit_code().await? == Some(0), "DuckDB failed");
    Ok(serde_json::from_slice(&db.stdout_to_vec().await?)?)
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn collector_preserves_events() -> Result<()> {
    let bucket = "diagnostics";
    let (_rustfs, endpoint, credential) = start_object_store(bucket).await?;
    let url = endpoint.origin().ascii_serialization();
    let client = s3(
        &endpoint.into(),
        bucket,
        &credential,
        Duration::from_secs(10),
        |ip| ip == Ipv4Addr::LOCALHOST,
    )?;
    let keys: BTreeMap<String, String> = serde_json::from_str(&credential)?;
    let mut private = tempfile::Builder::new();
    private.permissions(Permissions::from_mode(0o700));
    let input = private.tempdir()?;
    let data = private.tempdir()?;
    let settings = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/collector");
    let mut log = File::create(input.path().join("events.jsonl"))?;
    let collector = pinned_image(include_str!("collector/fluent-bit-image").trim())?
        .with_entrypoint("/fluent-bit/bin/fluent-bit")
        .with_cmd(["-c", "/settings/fluent-bit.conf"])
        .with_network("host")
        .with_user("0")
        .with_mount(read_only(&settings, "/settings"))
        .with_mount(read_only(input.path(), "/input"))
        .with_env_var("ENDPOINT", url)
        .with_env_var("BUCKET", bucket)
        .with_env_var("AWS_ACCESS_KEY_ID", &keys["ACCESS_KEY_ID"])
        .with_env_var("AWS_SECRET_ACCESS_KEY", &keys["ACCESS_SECRET_KEY"])
        .start()
        .await?;

    let prefix = ObjectPath::new("logs")?;
    let mut seen = BTreeSet::new();
    let mut columns = BTreeMap::from([("schema_version", "INTEGER"), ("truncated", "VARCHAR[]")]);
    for field in [
        "event_id",
        "time",
        "service",
        "severity",
        "message",
        "origin",
        "audience",
        "org",
        "env",
        "project",
        "app",
        "component",
        "workload",
        "package",
        "digest",
        "operation",
        "run",
        "trace_id",
        "span_id",
        "connection_id",
        "request_body",
        "response_body",
        "fields_json",
    ] {
        columns.insert(field, "VARCHAR");
    }
    let start = chrono::Utc::now().timestamp();
    let mut objects = Vec::new();
    for (name, message) in [
        ("A", "started"),
        ("B", "connection call"),
        ("C-date", "2026-12-17"),
        ("C-utc", "2026-12-17T10:00:00Z"),
        ("C-micros", "2026-12-17T10:00:00.123456Z"),
        ("C-local", "2026-12-17 10:00:00"),
        ("C-time", "10:00:00"),
        ("C-integer", "1765965600"),
        ("C-decimal", "12.5"),
        ("C-boolean", "true"),
        ("D", "ordinary message"),
        ("E", "connection call"),
    ] {
        let mut events = Vec::new();
        for line in batch(name, message) {
            let event: Value = serde_json::from_slice(&line)?;
            for field in event.as_object().unwrap().keys() {
                ensure!(
                    columns.contains_key(field.as_str()),
                    "undeclared column {field}"
                );
            }
            events.push(event);
            log.write_all(&line)?;
        }
        let key = timeout(Duration::from_secs(60), async {
            loop {
                let mut objects = client.store.list(Some(&prefix));
                while let Some(object) = objects.try_next().await? {
                    if seen.insert(object.location.to_string()) {
                        return Ok::<_, anyhow::Error>(ObjectPath::from(object.location));
                    }
                }
                ensure!(collector.exit_code().await?.is_none(), "collector exited");
                sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .with_context(|| format!("waiting for object {name}"))??;
        ensure!(
            key.as_ref().ends_with(".jsonl.gz"),
            "unexpected key for {name}"
        );
        let bytes = client.store.get(&key).await?.bytes().await?;
        ensure!(bytes.starts_with(&[0x1f, 0x8b]), "{name} lacks gzip magic");
        // Each PutObject writes one gzip member under 4 GiB. ISIZE ends its trailer.
        let uncompressed = u32::from_le_bytes(*bytes.last_chunk().context("missing gzip trailer")?);
        objects.push((name, events, bytes.len(), uncompressed));
        fs::write(data.path().join(format!("{name}.jsonl.gz")), bytes)?;
    }

    let end = chrono::Utc::now().timestamp() + 1;
    let types = columns
        .iter()
        .map(|(field, ty)| format!("'{field}':'{ty}'"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT * EXCLUDE (event_time) FROM (
            SELECT *, time::TIMESTAMPTZ AS event_time
            FROM read_json('/data/*.jsonl.gz', format='newline_delimited', compression='gzip',
                auto_detect=false, ignore_errors=false, maximum_object_size=20971520,
                columns={{{types}}})
         ) WHERE event_time >= to_timestamp({start}) AND event_time < to_timestamp({end})
         ORDER BY event_time"
    );
    let mut rows = duckdb(data.path(), &sql).await?;
    let mut summary = Vec::new();
    let mut passed = true;
    for (name, events, stored, uncompressed) in objects {
        let mut mismatches = BTreeSet::new();
        for event in events {
            let row = rows
                .iter()
                .position(|r| r["event_id"] == event["event_id"])
                .map(|i| rows.swap_remove(i));
            for &field in columns.keys() {
                // Indexing the original yields null for an absent optional field.
                if row.as_ref().and_then(|r| r.get(field)) != Some(&event[field]) {
                    mismatches.insert(field);
                }
            }
        }
        passed &= mismatches.is_empty();
        summary.push(
            json!({"object":name, "stored_bytes":stored, "uncompressed_bytes":uncompressed,
            "matched":mismatches.is_empty(), "mismatches":mismatches}),
        );
    }
    println!(
        "{}",
        json!({"objects":summary, "unexpected_rows":rows.len()})
    );
    ensure!(passed && rows.is_empty(), "archive changed log events");
    Ok(())
}
