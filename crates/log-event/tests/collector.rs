//! Check the stock collector's gzip files against the emitted JSON lines.

#[path = "collector/chart.rs"]
mod chart;
#[path = "collector/rotation.rs"]
mod rotation;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Permissions};
use std::io::Write;
use std::net::Ipv4Addr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use chrono::{SecondsFormat, SubsecRound as _, Utc};
use futures_util::TryStreamExt;
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};
use serde_json::{Value, json};
use testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{AccessMode, Mount, WaitFor, wait::ExitWaitStrategy},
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
use wamn_test_infrastructure::containers::{
    create_object_store_account, object_store_admin, pinned_image, start_object_store,
};

const CHART: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/charts/logs");
const POD: &str = "hostgroup-h-alpha-dev-abc123-xyz";
const NAMESPACE: &str = "alpha--dev";
const OTHER_NAMESPACE: &str = "customer-dev";
const UNLABELLED: &str = "alpha--other";
const CONTAINER: &str = "host";

fn collector_image() -> &'static str {
    include_str!("../../../deploy/charts/logs/values.yaml")
        .lines()
        .find_map(|line| line.trim().strip_prefix("repository: "))
        .expect("collector image")
}

const UPLOAD_TIMEOUT: Duration = Duration::from_secs(2);
const BUCKET: &str = "diagnostics";
const CLUSTER: &str = "local";
const ORG: &str = "alpha";
type Retention = BTreeMap<&'static str, u32>;

fn retention() -> Retention {
    include_str!("../../../deploy/charts/logs/files/retention")
        .lines()
        .map(|line| {
            let (level, duration) = line.split_once(' ').unwrap();
            (level, duration.parse().unwrap())
        })
        .collect()
}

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

fn application() -> LogContext<'static> {
    LogContext {
        audience: Audience::Application,
        origin: Origin::Guest,
        org: Some(ORG),
        env: Some("dev"),
        project: Some("demo"),
        app: Some("client"),
        ..Default::default()
    }
}

fn replacement(time: &str, bytes: &Value) -> Value {
    json!({"time":time,"message":"Invalid log event omitted","severity":"info","audience":"platform",
           "bytes":bytes, "cluster":CLUSTER,"namespace":NAMESPACE,"pod":POD,"container":CONTAINER})
}

fn write_input(input: &Path) -> Result<Vec<(&'static str, Value)>> {
    let log = |namespace: &str, container: &str| {
        File::create(input.join(format!(
            "{POD}_{namespace}_{container}-{}.log",
            "a".repeat(64)
        )))
    };
    let mut file = log(NAMESPACE, CONTAINER)?;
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
            let event_time = match group {
                // This stands for a line written two hours earlier and uploaded late.
                "late" => Some(now - chrono::Duration::hours(2)),
                // Both applications share an hour even if emission crosses the hour boundary.
                "applications" => Some(now),
                _ => None,
            };
            if let Some(stamp) = event_time {
                event["time"] = json!(stamp.to_rfc3339_opts(SecondsFormat::Micros, true));
                if group == "late" {
                    for field in ["cluster", "namespace", "pod", "container"] {
                        event[field] = json!("forged");
                    }
                }
                line = serde_json::to_vec(&event)?;
            }
            if group == "other_org" {
                cri(&mut log(OTHER_NAMESPACE, CONTAINER)?, &time, &line)?;
            } else {
                cri(&mut file, &time, &line)?;
            }
            events.push((group, event));
            Ok(())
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
    send(
        "cross_org",
        Severity::Error,
        &beta,
        "conflicting org",
        &empty,
    )?;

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
    for (disposition, log_payload, body) in [
        ("disabled", false, "private payload"),
        ("present", true, "__wamn_nope"),
    ] {
        app.connection = Some(Connection {
            connection_id: Some("example"),
            log_payload,
            request_body: Body::Complete(body.as_bytes()),
            ..Default::default()
        });
        send(disposition, Severity::Info, &app, "connection call", &empty)?;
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

    // Fluent Bit reads the fraction as a float, which can lose 1 ns. Whole milliseconds stay exact.
    let observed = (now - chrono::Duration::hours(3))
        .trunc_subsecs(3)
        .to_rfc3339_opts(SecondsFormat::Nanos, true);
    let mut invalid_lines = vec![
        "plain text".to_owned(),
        "café ☕".to_owned(),
        r#"{"audience":"application","org":"alpha","severity":"error","time":"2000-01-01T00:00:00Z"}"#.to_owned(),
    ];
    for (key, invalid) in [
        ("fields_json", json!({"detail":"text"})),
        ("truncated", json!("message")),
        ("truncated", json!({"field":"message"})),
        ("time", json!("2026-02-30T10:00:00.000000Z")),
        ("time", json!("2026-02-28T10:61:00.000000Z")),
    ] {
        emit(
            Severity::Info,
            &application(),
            "invalid",
            empty.as_object().unwrap(),
        );
        let mut event: Value = serde_json::from_slice(&lines.try_recv()?)?;
        event[key] = invalid;
        invalid_lines.push(event.to_string());
    }
    for text in invalid_lines {
        cri(&mut file, &observed, text.as_bytes())?;
        events.push(("replacement", replacement(&observed, &json!(text.len()))));
    }
    emit(
        Severity::Info,
        &application(),
        "unknown source",
        empty.as_object().unwrap(),
    );
    let mut unknown: Value = serde_json::from_slice(&lines.try_recv()?)?;
    unknown["container"] = json!(CONTAINER);
    unknown["kubernetes_namespace"] = json!({"name": UNLABELLED, "labels": {
        "wamn.dev/env":"true", "wamn.dev/org-name":ORG, "wamn.dev/org-workloads":"true"
    }});
    let text = unknown.to_string();
    // Any extra row fails the routing check, even if stored as platform text.
    cri(
        &mut log(NAMESPACE, "host-sidecar")?,
        &observed,
        text.as_bytes(),
    )?;
    cri(
        &mut log(ORG, CONTAINER)?,
        &observed,
        b"namespace outside the list",
    )?;
    cri(&mut log(UNLABELLED, CONTAINER)?, &observed, text.as_bytes())?;
    for (group, event) in &mut events {
        if *group == "replacement" {
            continue;
        }
        if *group == "cross_org" {
            event["org"] = json!(ORG);
        }
        event["cluster"] = json!(CLUSTER);
        event["namespace"] = json!(if *group == "other_org" {
            OTHER_NAMESPACE
        } else {
            NAMESPACE
        });
        event["pod"] = json!(POD);
        event["container"] = json!(CONTAINER);
    }
    Ok(events)
}

fn read_only(path: &Path, target: &str) -> Mount {
    Mount::bind_mount(path.to_str().unwrap(), target).with_access_mode(AccessMode::ReadOnly)
}

async fn duckdb(data: &Path, sql: &str) -> Result<Vec<Value>> {
    let db = pinned_image(include_str!("../../../deploy/duckdb-image").trim())?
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

async fn writer_account(rustfs: &Container) -> Result<(String, String)> {
    create_object_store_account(rustfs, "writer", json!([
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
    let command = object_store_admin(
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
    // wamn-81dt0: object_store reports refused LIST as Other. AccessDenied needs an object_store change.
    let failure = reader.list(prefix, None).try_next().await.err();
    store
        .list(prefix, None)
        .try_next()
        .await?
        .context("empty admin listing")?;
    if let Some(error) = failure {
        let error_type = error.type_();
        errors.push(
            json!({"list":prefix.map_or_else(|| "/".to_owned(), |p| p.to_string()),
            "type":format!("{error_type:?}")}),
        );
        return Ok(matches!(
            error_type,
            ObjectErrorType::AccessDenied | ObjectErrorType::Other
        ));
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
            .list(Some(&path), None)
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
    checks.insert("writer_get_denied", denied(writer.get(&path).await));
    checks.insert(
        "writer_list_denied",
        refused_list(writer, store, Some(&ObjectPath::new("logs")?), errors).await?,
    );
    checks.insert(
        "writer_outside_put_denied",
        denied(
            writer
                .put(&ObjectPath::new("other/event")?, Vec::new())
                .await,
        ),
    );
    for (check, client) in [
        ("reader_delete_denied", reader),
        ("writer_delete_denied", writer),
    ] {
        let failure = client.delete(&path).await.err();
        store.get(&path).await?.bytes().await?;
        checks.insert(
            check,
            failure
                .as_ref()
                .is_some_and(|e| e.type_() == ObjectErrorType::AccessDenied),
        );
        if let Some(error) = failure {
            errors.push(json!({"delete":check, "type":format!("{:?}",error.type_())}));
        }
    }
    Ok(())
}

async fn list_keys(store: &Objects) -> Result<Vec<String>> {
    let mut keys: Vec<_> = store
        .list(None, None)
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
    let settings = Path::new(CHART).join("files");
    // Preload the API responses in the stock Kubernetes filter's cache.
    let labels = |org: &str| {
        json!({
            "wamn.dev/org-name":org, "wamn.dev/env":"true", "wamn.dev/org-workloads":"true"
        })
    };
    for (namespace, labels) in [
        (NAMESPACE, labels(ORG)),
        (OTHER_NAMESPACE, labels("beta")),
        (
            ORG,
            json!({
                "wamn.dev/org-name":ORG, "wamn.dev/org":"true", "wamn.dev/org-workloads":"true"
            }),
        ),
        (UNLABELLED, json!({})),
    ] {
        fs::write(
            input.join(format!("{namespace}.namespace_meta")),
            json!({"metadata":{"name":namespace,"labels":labels}}).to_string(),
        )?;
    }
    let config = fs::read_to_string(settings.join("fluent-bit.conf"))?.replace(
        "Name kubernetes",
        "Name kubernetes\n    Kube_meta_preload_cache_dir /var/log/containers",
    );
    fs::write(input.join("test.conf"), config)?;
    Ok(pinned_image(collector_image())?
        .with_entrypoint("/fluent-bit/bin/fluent-bit")
        .with_cmd(["-c", "/var/log/containers/test.conf"])
        .with_network("host")
        .with_user(format!("{}:{}", owner.uid(), owner.gid()))
        .with_mount(Mount::bind_mount(
            buffer.join("s3").to_str().unwrap(),
            "/buffer",
        ))
        .with_env_var("STORE_DIR_LIMIT_SIZE", limit)
        .with_env_var("UPLOAD_TIMEOUT", format!("{}s", UPLOAD_TIMEOUT.as_secs()))
        .with_mount(read_only(&settings, "/fluent-bit/etc/conf"))
        .with_mount(read_only(input, "/var/log/containers"))
        .with_mount(Mount::bind_mount(
            buffer.join("tail").to_str().unwrap(),
            "/tail",
        ))
        .with_env_var("HTTP_SERVER", "Off")
        .with_env_var("USE_TAG_FOR_META", "On")
        .with_env_var("REGION", "us-east-1")
        .with_env_var("TLS", "Off")
        .with_env_var("ENDPOINT", url)
        .with_env_var("CLUSTER", CLUSTER)
        .with_env_var("LOG_PATH", "/var/log/containers/*.log")
        .with_env_var("BUCKET", BUCKET)
        .with_env_var("AWS_ACCESS_KEY_ID", access)
        .with_env_var("AWS_SECRET_ACCESS_KEY", secret)
        .start()
        .await?)
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn collector_preserves_events() -> Result<()> {
    let days = retention();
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
    let (reader_id, reader_secret) = create_object_store_account(&rustfs, "reader", grants).await?;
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
    let events = write_input(input.path())?;
    let buffer = private.tempdir()?;
    fs::create_dir(buffer.path().join("tail"))?;
    fs::create_dir(buffer.path().join("s3"))?;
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
    let mut columns = BTreeMap::from([
        ("bytes", "INTEGER"),
        ("schema_version", "INTEGER"),
        ("truncated", "VARCHAR[]"),
    ]);
    for field in [
        "cluster",
        "namespace",
        "pod",
        "container",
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
    // The typed read cannot see extra fields carrying the original text.
    let mut replacements = duckdb(
        data.path(),
        "SELECT json AS record FROM read_json_objects('/data/*.jsonl.gz',
            format='newline_delimited', compression='gzip', maximum_object_size=20971520)
         WHERE json_exists(json, '$.bytes')",
    )
    .await?;
    let mut checks = BTreeMap::new();
    let mut routing = true;
    let mut shared = None;
    for (group, event) in events {
        let row = rows
            .iter()
            .position(|r| {
                r["event_id"] == event["event_id"]
                    && r["message"] == event["message"]
                    && r["bytes"] == event["bytes"]
            })
            .map(|i| rows.swap_remove(i));
        let mut matched = event
            .as_object()
            .unwrap()
            .keys()
            .all(|k| columns.contains_key(k.as_str()))
            && columns
                .keys()
                .all(|&key| row.as_ref().and_then(|r| r.get(key)) == Some(&event[key]));
        if group == "replacement" {
            let index = replacements
                .iter()
                .position(|r| {
                    let record = &r["record"];
                    record["bytes"].as_f64() == event["bytes"].as_f64()
                        && record == &replacement(event["time"].as_str().unwrap(), &record["bytes"])
                })
                .context("missing exact replacement")?;
            replacements.swap_remove(index);
        }
        if matches!(group, "disabled" | "present")
            && let Some(row) = &row
        {
            let fields: Value = serde_json::from_str(
                row["fields_json"]
                    .as_str()
                    .context("missing body details")?,
            )?;
            matched &=
                row["request_body"] == "__wamn_nope" && fields["request_body_disposition"] == group;
        }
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
    checks.insert(
        "routing",
        routing && rows.is_empty() && replacements.is_empty(),
    );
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
