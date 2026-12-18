//! Check the stock collector's gzip files against the emitted JSON lines.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Permissions};
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use chrono::{SecondsFormat, Utc};
use futures_util::TryStreamExt;
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};
use serde_json::{Value, json};
use testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{AccessMode, CmdWaitFor, ExecCommand, Mount, WaitFor, wait::ExitWaitStrategy},
    runners::AsyncRunner,
};
use tokio::time::{Instant, sleep, timeout};
use tracing_subscriber::layer::SubscriberExt;
use wamn_log_event::{
    Audience, Body, Connection, FIELDS_LIMIT, JsonLayer, LogContext, Origin, Severity, emit,
};
use wamn_storage::{
    client::s3,
    store::{ObjectError, ObjectErrorType, ObjectPath, Objects},
};
use wamn_test_infrastructure::containers::{OBJECT_STORE_PORT, pinned_image, start_object_store};

const UPLOAD_TIMEOUT: Duration = Duration::from_secs(2);
const BUCKET: &str = "diagnostics";
const CLUSTER: &str = "local";
const ORG: &str = "alpha";
type Retention = BTreeMap<&'static str, u32>;

fn prefix(event: &Value, days: &Retention) -> String {
    let scope = if event["audience"] == "application" {
        format!("apps/org={}", event["org"].as_str().unwrap())
    } else {
        format!("platform/cluster={CLUSTER}")
    };
    let duration = days[event["severity"].as_str().unwrap()];
    let hour = &event["time"].as_str().unwrap()[..13];
    format!("logs/retention={duration}d/{scope}/hour={hour}")
}

fn cri(file: &mut File, time: &str, text: &[u8]) -> Result<()> {
    let mut parts = text.chunks(16 * 1024).peekable();
    while let Some(part) = parts.next() {
        let flag = if parts.peek().is_some() { 'P' } else { 'F' };
        write!(file, "{time} stderr {flag} ")?;
        file.write_all(part)?;
        file.write_all(b"\n")?;
    }
    Ok(())
}

fn write_input(mut file: File) -> Result<Vec<(&'static str, Value)>> {
    let (sender, lines) = mpsc::channel();
    let layer = JsonLayer {
        service: "host",
        writer: move |line: Vec<u8>| sender.send(line).unwrap(),
    };
    let _subscriber = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    let now = Utc::now();
    let time = now.to_rfc3339_opts(SecondsFormat::Nanos, true);
    let mut events = Vec::new();
    let mut send =
        |group, level, context: &LogContext<'_>, message: &str, fields: &Value| -> Result<()> {
            emit(level, context, message, fields.as_object().unwrap());
            let mut line = lines.try_recv()?;
            line.pop();
            let mut event: Value = serde_json::from_slice(&line)?;
            if group == "late" {
                // This stands for a line written two hours earlier and uploaded late.
                event["time"] = json!(
                    (now - chrono::Duration::hours(2)).to_rfc3339_opts(SecondsFormat::Micros, true)
                );
                line = serde_json::to_vec(&event)?;
            }
            cri(&mut file, &time, &line)?;
            events.push((group, event));
            Ok(())
        };
    let application = || LogContext {
        audience: Audience::Application,
        origin: Origin::Guest,
        org: Some(ORG),
        env: Some("dev"),
        project: Some("demo"),
        app: Some("client"),
        ..Default::default()
    };
    let mut app = application();
    let empty = json!({});
    let full = json!({"detail":"x".repeat(FIELDS_LIMIT)});
    send("fields", Severity::Warn, &app, "details", &full)?;
    send("late", Severity::Info, &app, "delayed", &empty)?;
    send("applications", Severity::Info, &app, "first", &empty)?;
    let other = LogContext {
        env: Some("test"),
        project: Some("tools"),
        app: Some("worker"),
        ..application()
    };
    send("applications", Severity::Info, &other, "second", &empty)?;
    let fields = json!({"org":"beta","audience":"platform","severity":"error","time":"2000-01-01T00:00:00Z"});
    send("nested_identity", Severity::Debug, &app, "fields", &fields)?;
    let platform = LogContext {
        audience: Audience::Platform,
        ..application()
    };
    send(
        "platform",
        Severity::Critical,
        &platform,
        "internal",
        &empty,
    )?;
    let beta = LogContext {
        org: Some("beta"),
        ..application()
    };
    send("other_org", Severity::Error, &beta, "other", &empty)?;

    let _trace = opentelemetry::Context::new()
        .with_remote_span_context(SpanContext::new(
            TraceId::from(123),
            SpanId::from(456),
            TraceFlags::default(),
            true,
            TraceState::default(),
        ))
        .attach();
    app.origin = Origin::Native;
    for text in [
        "2026-12-17",
        "2026-12-17T10:00:00Z",
        "2026-12-17T10:00:00.123456Z",
        "2026-12-17T10:00:00+02:00",
        "2026-12-17T10:00:00-05:30",
        "2026-12-17 10:00:00",
        "10:00:00",
        "1765965600",
        "12.5",
        "007",
        "00012.50",
        "null",
        "true",
        "false",
        "",
        "ordinary",
    ] {
        let fields = json!({"text":text, "nested":{"values":[null, text]}});
        app.connection = Some(Connection {
            connection_id: Some("example"),
            log_payload: true,
            request_body: Body::Complete(text.as_bytes()),
            response_body: Body::Complete(text.as_bytes()),
        });
        send("text", Severity::Trace, &app, text, &fields)?;
    }
    let request = vec![1; 1 << 20];
    let response = vec![2; 1 << 20];
    app.connection = Some(Connection {
        connection_id: Some("example"),
        log_payload: true,
        request_body: Body::Complete(&request),
        response_body: Body::Complete(&response),
    });
    send(
        "reassembly",
        Severity::Error,
        &app,
        "connection call",
        &empty,
    )?;

    let observed = (now - chrono::Duration::hours(3)).to_rfc3339_opts(SecondsFormat::Nanos, true);
    for text in [
        "plain text",
        r#"{"audience":"application","org":"alpha","severity":"error","time":"2000-01-01T00:00:00Z"}"#,
    ] {
        cri(&mut file, &observed, text.as_bytes())?;
        events.push((
            "platform_text",
            json!({"time":observed,"message":text,"severity":"info","audience":"platform"}),
        ));
    }
    Ok(events)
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

type Container = ContainerAsync<GenericImage>;

fn admin(script: &str) -> ExecCommand {
    let command = format!(
        r#"
        export RC_HOST_local="http://${{RUSTFS_ACCESS_KEY}}:${{RUSTFS_SECRET_KEY}}@127.0.0.1:{OBJECT_STORE_PORT}"
        {script}"#
    );
    ExecCommand::new(["sh", "-ec", &command]).with_cmd_ready_condition(CmdWaitFor::exit_code(0))
}

async fn account(rustfs: &Container, role: &str, statements: Value) -> Result<(String, String)> {
    let mut random = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let secret = format!("{:032x}", u128::from_ne_bytes(random));
    let user = format!("{:020x}", uuid::Uuid::now_v7().as_u128() >> 48);
    let policy = json!({"Version":"2012-10-17","Statement":statements}).to_string();
    let command = admin(
        r#"
        printf '%s' "$POLICY" > "/tmp/$ROLE.json"
        rc admin user add local/ "$ACCOUNT" "$SECRET" >/dev/null || exit 11
        rc admin policy create local/ "$ROLE" "/tmp/$ROLE.json" >/dev/null || exit 12
        rc admin policy attach local/ "$ROLE" --user "$ACCOUNT" >/dev/null || exit 13
    "#,
    )
    .with_env_vars([
        ("ACCOUNT", user.as_str()),
        ("SECRET", secret.as_str()),
        ("ROLE", role),
        ("POLICY", &policy),
    ]);
    rustfs
        .exec(command)
        .await
        .with_context(|| format!("create {role}"))?;
    Ok((user, secret))
}

async fn writer_account(rustfs: &Container) -> Result<(String, String)> {
    account(rustfs, "writer", json!([
        {"Effect":"Allow","Action":["s3:PutObject"],"Resource":[format!("arn:aws:s3:::{BUCKET}/logs/*")]}
    ])).await
}

async fn lifecycle(rustfs: &Container, rules: &BTreeMap<String, u32>) -> Result<bool> {
    let entries: Vec<_> = rules
        .iter()
        .map(|(prefix, days)| {
            json!({"id": format!("logs-{days}"), "prefix": prefix,
            "status": "Enabled", "expiration": {"days": days}})
        })
        .collect();
    let command = admin(
        r#"
        printf '%s' "$RULES" > /tmp/rules.json
        rc ilm rule import "local/$BUCKET" /tmp/rules.json >/dev/null
        rc ilm rule export "local/$BUCKET"
    "#,
    )
    .with_env_vars([
        ("RULES", json!({"rules":entries}).to_string()),
        ("BUCKET", BUCKET.to_owned()),
    ]);
    let output = rustfs.exec(command).await?.stdout_to_vec().await?;
    let config: Value = serde_json::from_slice(&output)?;
    let actual = config["rules"]
        .as_array()
        .context("missing lifecycle rules")?;
    Ok(actual.len() == rules.len()
        && entries.iter().all(|entry| {
            actual.iter().any(|rule| {
                rule["status"] == "Enabled"
                    && rule["prefix"] == entry["prefix"]
                    && rule["expiration"]["days"] == entry["expiration"]["days"]
            })
        }))
}

fn denied<T>(result: Result<T, ObjectError>) -> bool {
    matches!(result, Err(e) if e.type_() == ObjectErrorType::AccessDenied)
}

async fn refused_list(
    reader: &Objects,
    store: &Objects,
    prefix: Option<&ObjectPath>,
    errors: &mut Vec<Value>,
) -> Result<bool> {
    let failure = reader.list(prefix).try_next().await.err();
    store
        .list(prefix)
        .try_next()
        .await?
        .context("empty admin listing")?;
    if let Some(error) = failure {
        errors.push(
            json!({"list":prefix.map_or_else(|| "/".to_owned(), |p| p.to_string()),
            "type":format!("{:?}",error.type_())}),
        );
        return Ok(true);
    }
    Ok(false)
}

async fn permissions(
    store: &Objects,
    writer: &Objects,
    reader: &Objects,
    keys: &[String],
    scopes: &[String],
    checks: &mut BTreeMap<&'static str, bool>,
    errors: &mut Vec<Value>,
) -> Result<()> {
    checks.insert(
        "root_list_denied",
        refused_list(reader, store, None, errors).await?,
    );
    for scope in scopes {
        let path = ObjectPath::new(scope)?;
        let listed: BTreeSet<_> = reader
            .list(Some(&path))
            .map_ok(|o| o.location.to_string())
            .try_collect()
            .await
            .with_context(|| format!("list {scope}"))?;
        let expected = keys.iter().filter(|key| key.starts_with(scope));
        *checks.entry("reader_list").or_insert(true) &=
            !listed.is_empty() && listed.iter().eq(expected);
    }
    for key in keys {
        let path = ObjectPath::new(key)?;
        if scopes.iter().any(|scope| key.starts_with(scope)) {
            reader
                .get(&path)
                .await
                .with_context(|| format!("read {key}"))?
                .bytes()
                .await?;
        } else {
            let parent = ObjectPath::new(key.rsplit_once('/').unwrap().0)?;
            *checks.entry("foreign_get_denied").or_insert(true) &= denied(reader.get(&path).await);
            *checks.entry("foreign_list_denied").or_insert(true) &=
                refused_list(reader, store, Some(&parent), errors).await?;
        }
    }
    let key = keys
        .iter()
        .find(|key| key.starts_with(&scopes[0]))
        .context("missing reader object")?;
    let path = ObjectPath::new(key)?;
    checks.insert(
        "reader_put_denied",
        denied(reader.put(&path, Vec::new()).await),
    );
    for (check, client) in [
        ("reader_delete_denied", reader),
        ("writer_delete_denied", writer),
    ] {
        let failure = client.delete(&path).await.err();
        store.get(&path).await?.bytes().await?;
        checks.insert(check, failure.is_some());
        if let Some(error) = failure {
            errors.push(json!({"delete":check, "type":format!("{:?}",error.type_())}));
        }
    }
    Ok(())
}

async fn list_keys(store: &Objects) -> Result<Vec<String>> {
    let mut keys: Vec<_> = store
        .list(None)
        .map_ok(|object| object.location.to_string())
        .try_collect()
        .await?;
    keys.sort_unstable();
    Ok(keys)
}

async fn wait_for_uploads(
    store: &Objects,
    collector: &Container,
    expected: &BTreeSet<String>,
) -> Result<Vec<String>> {
    let mut previous = Vec::new();
    let mut changed = Instant::now();
    let result = timeout(Duration::from_secs(35), async {
        loop {
            let keys = list_keys(store).await?;
            let mut missing: BTreeSet<_> = expected.iter().map(String::as_str).collect();
            for key in &keys {
                let (parent, file) = key.rsplit_once('/').context("missing prefix")?;
                ensure!(
                    expected.contains(parent)
                        && file
                            .strip_suffix(".jsonl.gz")
                            .is_some_and(|id| !id.is_empty()),
                    "unexpected key {key}"
                );
                missing.remove(parent);
            }
            if keys != previous {
                previous = keys;
                changed = Instant::now();
            } else if missing.is_empty() && changed.elapsed() > UPLOAD_TIMEOUT {
                return Ok(std::mem::take(&mut previous));
            }
            ensure!(collector.exit_code().await?.is_none(), "collector exited");
            sleep(Duration::from_millis(250)).await;
        }
    })
    .await;
    result.with_context(|| {
        format!("archive did not settle, expected {expected:?}, saw {previous:?}")
    })?
}

async fn start_collector(
    input: &Path,
    buffer: &Path,
    limit: &str,
    url: String,
    access: String,
    secret: String,
) -> Result<Container> {
    let owner = buffer.metadata()?;
    let settings = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/collector");
    Ok(
        pinned_image(include_str!("collector/fluent-bit-image").trim())?
            .with_entrypoint("/fluent-bit/bin/fluent-bit")
            .with_cmd(["-c", "/settings/fluent-bit.conf"])
            .with_network("host")
            .with_user(format!("{}:{}", owner.uid(), owner.gid()))
            .with_mount(Mount::bind_mount(buffer.to_str().unwrap(), "/buffer"))
            .with_env_var("STORE_DIR_LIMIT_SIZE", limit)
            .with_env_var("UPLOAD_TIMEOUT", format!("{}s", UPLOAD_TIMEOUT.as_secs()))
            .with_mount(read_only(&settings, "/settings"))
            .with_mount(read_only(input, "/input"))
            .with_env_var("ENDPOINT", url)
            .with_env_var("CLUSTER", CLUSTER)
            .with_env_var("LOG_PATH", "/input/events.log")
            .with_env_var("BUCKET", BUCKET)
            .with_env_var("AWS_ACCESS_KEY_ID", access)
            .with_env_var("AWS_SECRET_ACCESS_KEY", secret)
            .start()
            .await?,
    )
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn collector_preserves_events() -> Result<()> {
    let days: Retention = include_str!("collector/retention")
        .lines()
        .map(|line| {
            let (level, duration) = line.split_once(' ').unwrap();
            (level, duration.parse().unwrap())
        })
        .collect();
    let rules: BTreeMap<_, _> = days
        .values()
        .map(|&n| (format!("logs/retention={n}d/"), n))
        .collect();
    let scopes: Vec<_> = rules
        .keys()
        .map(|p| format!("{p}apps/org={ORG}/"))
        .collect();
    let (rustfs, endpoint, credential) = start_object_store(BUCKET).await?;
    let arn = format!("arn:aws:s3:::{BUCKET}");
    let (access, secret) = writer_account(&rustfs).await?;
    let prefixes: Vec<_> = scopes.iter().map(|p| format!("{p}*")).collect();
    let resources: Vec<_> = prefixes.iter().map(|p| format!("{arn}/{p}")).collect();
    let grants = json!([
        {"Effect":"Allow", "Action":["s3:GetObject"], "Resource":resources},
        {"Effect":"Allow", "Action":["s3:ListBucket"], "Resource":[arn],
            "Condition":{"StringLike":{"s3:prefix":prefixes}}}
    ]);
    let (reader_id, reader_secret) = account(&rustfs, "reader", grants).await?;
    let url = endpoint.origin().ascii_serialization();
    let definition = endpoint.into();
    let client = |key: &str| {
        s3(&definition, BUCKET, key, Duration::from_secs(10), |ip| {
            ip == Ipv4Addr::LOCALHOST
        })
        .map(|c| c.store)
    };
    let store = client(&credential)?;
    let user = |id: &str, password: &str| {
        client(&json!({"ACCESS_KEY_ID":id, "ACCESS_SECRET_KEY":password}).to_string())
    };
    let writer = user(&access, &secret)?;
    let reader = user(&reader_id, &reader_secret)?;
    let mut private = tempfile::Builder::new();
    private.permissions(Permissions::from_mode(0o700));
    let input = private.tempdir()?;
    let data = private.tempdir()?;
    let start = (Utc::now() - chrono::Duration::hours(4)).timestamp();
    let events = write_input(File::create(input.path().join("events.log"))?)?;
    let buffer = private.tempdir()?;
    let collector =
        start_collector(input.path(), buffer.path(), "64M", url, access, secret).await?;
    let expected = events
        .iter()
        .map(|(_, event)| prefix(event, &days))
        .collect();
    let keys = wait_for_uploads(&store, &collector, &expected).await?;
    let mut summary = Vec::new();
    let mut sources = BTreeMap::new();
    for (index, key) in keys.iter().enumerate() {
        let bytes = store.get(&ObjectPath::new(key)?).await?.bytes().await?;
        ensure!(bytes.starts_with(&[0x1f, 0x8b]), "{key} lacks gzip magic");
        // PutObject writes a single gzip member under 4 GiB. ISIZE ends its trailer.
        let uncompressed = u32::from_le_bytes(*bytes.last_chunk().context("missing gzip trailer")?);
        summary
            .push(json!({"key":key,"stored_bytes":bytes.len(),"uncompressed_bytes":uncompressed}));
        let file = format!("{index}.jsonl.gz");
        sources.insert(format!("/data/{file}"), key.rsplit_once('/').unwrap().0);
        fs::write(data.path().join(file), bytes)?;
    }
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
    let end = Utc::now().timestamp() + 1;
    let types = columns
        .iter()
        .map(|(field, ty)| format!("'{field}':'{ty}'"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT * EXCLUDE (event_time) FROM (
            SELECT filename, *, time::TIMESTAMPTZ AS event_time
            FROM read_json('/data/*.jsonl.gz', format='newline_delimited', compression='gzip',
                auto_detect=false, ignore_errors=false, maximum_object_size=20971520,
                columns={{{types}}})
         ) WHERE event_time >= to_timestamp({start}) AND event_time < to_timestamp({end})
         ORDER BY event_time"
    );
    let mut rows = duckdb(data.path(), &sql).await?;
    let mut checks = BTreeMap::new();
    let mut routing = true;
    let mut shared = None;
    for (group, event) in events {
        let row = rows
            .iter()
            .position(|r| r["event_id"] == event["event_id"] && r["message"] == event["message"])
            .map(|i| rows.swap_remove(i));
        let matched = event
            .as_object()
            .unwrap()
            .keys()
            .all(|k| columns.contains_key(k.as_str()))
            && columns
                .keys()
                .all(|&key| row.as_ref().and_then(|r| r.get(key)) == Some(&event[key]));
        let parent = row
            .as_ref()
            .and_then(|r| r["filename"].as_str())
            .and_then(|file| sources.get(file))
            .copied();
        let mut routed = parent == Some(prefix(&event, &days).as_str());
        if group == "applications" {
            routed &= *shared.get_or_insert(parent) == parent;
        }
        routing &= routed;
        *checks.entry(group).or_insert(true) &= matched && routed;
    }
    checks.insert("routing", routing && rows.is_empty());
    let mut errors = Vec::new();
    let access_check = permissions(
        &store,
        &writer,
        &reader,
        &keys,
        &scopes,
        &mut checks,
        &mut errors,
    )
    .await;
    let expiry_check = lifecycle(&rustfs, &rules).await;
    checks.insert("reader_get", access_check.is_ok());
    checks.insert("lifecycle", matches!(expiry_check, Ok(true)));
    println!(
        "{}",
        json!({"objects":summary, "checks":checks,"refusals":errors})
    );
    access_check.context("check archive permissions")?;
    expiry_check.context("check lifecycle")?;
    ensure!(checks.values().all(|&ok| ok), "archive checks failed");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker; run once by hand, store outage"]
async fn collector_store_outage() -> Result<()> {
    use tokio::net::{TcpListener, TcpStream};

    fn size(path: &Path) -> std::io::Result<u64> {
        let mut bytes = 0;
        for entry in fs::read_dir(path)? {
            let path = entry?.path();
            let metadata = match path.metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                other => other?,
            };
            bytes += if metadata.is_dir() {
                size(&path)?
            } else {
                metadata.len()
            };
        }
        Ok(bytes)
    }

    fn append(file: &mut File, large: bool) -> Result<Vec<String>> {
        let (sender, lines) = mpsc::channel();
        let layer = JsonLayer {
            service: "host",
            writer: move |line: Vec<u8>| sender.send(line).unwrap(),
        };
        let _subscriber =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
        let mut ids = Vec::new();
        let mut random = File::open("/dev/urandom")?;
        for _ in 0..50 {
            // Keep the larger batch above 1 MiB even after gzip.
            let mut bytes = vec![0; if large { 96 * 1024 } else { 128 }];
            random.read_exact(&mut bytes)?;
            for b in &mut bytes {
                *b = b'a' + *b % 26;
            }
            let fields = json!({"detail":String::from_utf8(bytes)?});
            emit(
                Severity::Info,
                &LogContext::default(),
                "outage",
                fields.as_object().unwrap(),
            );
            let mut line = lines.try_recv()?;
            line.pop();
            let event: Value = serde_json::from_slice(&line)?;
            ids.push(event["event_id"].as_str().unwrap().to_owned());
            cri(file, event["time"].as_str().unwrap(), &line)?;
        }
        Ok(ids)
    }

    fn delivery(sent: &[String], counts: &BTreeMap<String, usize>) -> Value {
        let mut delivered = Vec::new();
        let mut missing = Vec::new();
        let mut duplicated = BTreeMap::new();
        for id in sent {
            let n = counts.get(id).copied().unwrap_or_default();
            if n == 0 {
                missing.push(id);
            } else {
                delivered.push(id);
                if n > 1 {
                    duplicated.insert(id, n);
                }
            }
        }
        json!({"sent":sent.len(), "delivered":delivered.len(), "lost":missing.len(),
            "duplicated":duplicated.len(), "delivered_ids":delivered, "missing_ids":missing,
            "duplicate_counts":duplicated})
    }

    for (limit, large) in [("64M", false), ("1M", true)] {
        let (rustfs, mut endpoint, credential) = start_object_store(BUCKET).await?;
        let (access, secret) = writer_account(&rustfs).await?;

        // Docker can reassign the loopback port on restart. Keep the collector's endpoint fixed.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let (target, port) = tokio::sync::watch::channel(endpoint.port().unwrap());
        endpoint
            .set_port(Some(listener.local_addr()?.port()))
            .unwrap();
        let relay = tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let current = *port.borrow();
                if current == 0 {
                    continue;
                }
                tokio::spawn(async move {
                    if let Ok(mut server) = TcpStream::connect((Ipv4Addr::LOCALHOST, current)).await
                    {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
            }
        });
        let url = endpoint.origin().ascii_serialization();
        let store = s3(
            &endpoint.into(),
            BUCKET,
            &credential,
            Duration::from_secs(10),
            |ip| ip == Ipv4Addr::LOCALHOST,
        )?
        .store;
        list_keys(&store).await?;
        let mut private = tempfile::Builder::new();
        private.permissions(Permissions::from_mode(0o700));
        let input = private.tempdir()?;
        let buffer = private.tempdir()?;
        let data = private.tempdir()?;
        let mut file = File::create(input.path().join("events.log"))?;
        let collector =
            start_collector(input.path(), buffer.path(), limit, url, access, secret).await?;
        target.send(0)?;
        rustfs.stop().await?;
        ensure!(collector.is_running().await?, "collector failed to start");
        let mut output = file.try_clone()?;
        let writing = tokio::task::spawn_blocking(move || append(&mut output, large));
        let mut peak = 0;
        let until = Instant::now() + UPLOAD_TIMEOUT * 5;
        while !writing.is_finished() || Instant::now() < until {
            peak = peak.max(size(buffer.path())?);
            sleep(Duration::from_millis(50)).await;
        }
        let sent = writing.await??;
        rustfs.start().await?;
        let ready = format!(
            "curl -fsS --retry 20 --retry-connrefused --retry-delay 1 --max-time 5 http://127.0.0.1:{OBJECT_STORE_PORT}/health/ready >/dev/null"
        );
        rustfs.exec(admin(&ready)).await?;
        target.send(rustfs.get_host_port_ipv4(OBJECT_STORE_PORT).await?)?;
        list_keys(&store).await?;
        let after = if large {
            append(&mut file, false)?
        } else {
            Vec::new()
        };

        let mut keys = Vec::new();
        let start = Instant::now();
        let mut changed = start;
        while start.elapsed() < Duration::from_secs(45) {
            let current = list_keys(&store).await?;
            if current != keys {
                changed = Instant::now();
                keys = current;
            }
            if !keys.is_empty()
                && changed.elapsed() > UPLOAD_TIMEOUT * 4
                && size(buffer.path())? == 0
            {
                break;
            }
            sleep(Duration::from_millis(250)).await;
        }
        let settled = changed.elapsed() > UPLOAD_TIMEOUT;
        let remaining = size(buffer.path())?;
        let mut counts = BTreeMap::new();
        for (i, key) in keys.iter().enumerate() {
            let bytes = store.get(&ObjectPath::new(key)?).await?.bytes().await?;
            fs::write(data.path().join(format!("{i}.jsonl.gz")), bytes)?;
        }
        if !keys.is_empty() {
            let rows = duckdb(
                data.path(),
                "SELECT event_id FROM read_json('/data/*.jsonl.gz',
                format='newline_delimited',compression='gzip',auto_detect=false,ignore_errors=false,
                maximum_object_size=20971520,columns={'event_id':'VARCHAR'})",
            )
            .await?;
            for row in rows {
                if let Some(id) = row["event_id"].as_str() {
                    *counts.entry(id.to_owned()).or_default() += 1;
                }
            }
        }
        println!(
            "{}",
            json!({"limit":limit,"peak_bytes":peak,"objects":keys.len(),
            "settled":settled, "remaining_buffer_bytes":remaining,
            "collector_exit":collector.exit_code().await?, "during":delivery(&sent,&counts),
            "after":large.then(||delivery(&after,&counts)),
            "second_set_arrived":large.then(||after.iter().all(|id|counts.contains_key(id)))})
        );
        relay.abort();
    }
    Ok(())
}
