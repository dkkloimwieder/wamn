//! Check the stock collector's Parquet files against the emitted JSON lines.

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
    ensure!(
        db.exit_code().await? == Some(0),
        "DuckDB failed: {}",
        String::from_utf8_lossy(&db.stderr_to_vec().await?)
    );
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
    let mut originals = BTreeMap::new();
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
            events.push(serde_json::from_slice::<Value>(&line)?);
            log.write_all(&line)?;
        }
        originals.insert(name, events);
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
        let bytes = client.store.get(&key).await?.bytes().await?;
        fs::write(data.path().join(format!("{name}.parquet")), bytes)?;
    }
    std::io::stdout().write_all(&collector.stdout_to_vec().await?)?;
    check(data.path(), &originals).await
}

// Parquet lists include child rows. Compare the whole subtree as one column.
async fn schema(data: &Path, name: &str) -> Result<BTreeMap<String, Vec<Value>>> {
    let sql = format!(
        "SELECT name, type, logical_type, converted_type, repetition_type, num_children
         FROM parquet_schema('/data/{name}.parquet')"
    );
    let mut rows = duckdb(data, &sql).await?.into_iter().skip(1);
    let mut columns = BTreeMap::new();
    while let Some(row) = rows.next() {
        let column = row["name"].as_str().unwrap().to_owned();
        let mut parts = vec![row];
        let mut index = 0;
        while index < parts.len() {
            let children = parts[index]["num_children"].as_u64().unwrap_or(0);
            parts.extend(rows.by_ref().take(usize::try_from(children)?));
            index += 1;
        }
        columns.insert(column, parts);
    }
    Ok(columns)
}

async fn check(data: &Path, originals: &BTreeMap<&str, Vec<Value>>) -> Result<()> {
    let mut schemas = BTreeMap::new();
    for &name in originals.keys() {
        schemas.insert(name, schema(data, name).await?);
    }
    let columns: BTreeSet<_> = schemas.values().flat_map(|s| s.keys()).collect();
    let mut missing = BTreeMap::new();
    let mut changed = BTreeSet::new();
    for &column in &columns {
        let text = originals
            .values()
            .flatten()
            .any(|event| event[column].is_string());
        let mut first = None;
        for (&name, schema) in &schemas {
            let Some(parts) = schema.get(column) else {
                missing.entry(name).or_insert_with(Vec::new).push(column);
                continue;
            };
            let field = &parts[0];
            let utf8 = field["type"] == "BYTE_ARRAY"
                && (field["converted_type"] == "UTF8" || field["logical_type"] == "StringType()");
            if first.is_some_and(|other| other != parts) || (text && !utf8) {
                changed.insert(column);
            }
            first = Some(parts);
        }
    }

    let read = duckdb(
        data,
        "SELECT * FROM read_parquet('/data/*.parquet',
        union_by_name=true, hive_partitioning=false, filename=false)",
    )
    .await;
    let mut rows = read
        .as_deref()
        .unwrap_or_default()
        .iter()
        .collect::<Vec<_>>();
    let mut comparisons = Vec::new();
    let mut passed = changed.is_empty();
    for (&name, events) in originals {
        for event in events {
            let row = rows
                .iter()
                .position(|row| row["event_id"] == event["event_id"])
                .map(|i| rows.swap_remove(i));
            let mut mismatches = Vec::new();
            let mut values = BTreeMap::new();
            for (key, original) in event.as_object().unwrap() {
                let decoded = row.and_then(|r| r.get(key));
                if decoded != Some(original) {
                    mismatches.push(key);
                    if original
                        .as_str()
                        .map_or_else(|| original.to_string().len(), str::len)
                        <= 64
                    {
                        values.insert(key, json!({"original": original, "decoded": decoded}));
                    }
                }
            }
            let nulls = columns
                .iter()
                .filter(|key| event.get(**key).is_none() || !schemas[name].contains_key(**key))
                .all(|key| row.and_then(|r| r.get(*key)) == Some(&Value::Null));
            passed &= mismatches.is_empty() && nulls;
            comparisons.push(json!({"object": name, "event_id": event["event_id"],
                "mismatches": mismatches, "values": values, "missing_are_null": nulls}));
        }
    }
    println!(
        "{}",
        json!({"schemas":schemas, "missing":missing, "type_changes":changed,
        "comparisons":comparisons, "unexpected_rows":rows.len(), "read_ok":read.is_ok()})
    );
    passed &= rows.is_empty();
    read?;
    ensure!(passed, "archive changed log events");
    Ok(())
}
