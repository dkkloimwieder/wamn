//! Follow container output from the node to completed log objects.
mod common;

use anyhow::{Context as _, Result, ensure};
use common::{
    App, Cluster, PLATFORM,
    host::{self, FIXTURE},
    request::until,
};
use futures_util::TryStreamExt as _;
use k8s_openapi::api::core::v1::{ConfigMap, Pod};
use kube::{
    Api, Client, ResourceExt as _,
    api::{AttachParams, DeleteParams, ListParams, LogParams, PostParams},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::AsyncWriteExt as _,
    process::Command,
    time::{Instant, sleep, timeout},
};
use tracing_subscriber::layer::SubscriberExt as _;
use uuid::Uuid;
use wamn_log_event::{
    Body, Connection, FIELDS_LIMIT, JsonLayer, LogContext, MESSAGE_LIMIT, Severity, emit,
};
use wamn_platform_install::install::{LOGS, LOGS_WRITER, WRITER_KEYS};
use wamn_storage::{
    client::s3,
    store::{ObjectError, ObjectErrorType, ObjectPath, Objects},
};

const SOURCES: &str = include_str!("../../../deploy/charts/logs/files/sources");
const RETENTION: &str = include_str!("../../../deploy/charts/logs/files/retention");
const WAIT: Duration = Duration::from_secs(120);
const PADDING_LINE_BYTES: usize = 8192;
const SIDECAR: &str = "host-sidecar";
const OUTSIDE: &str = "default";

common::journey! {
    "requires: cluster, docker, bin:helm, bin:gzip, env:WAMN_RESULTS",
    async fn collector_preserves_container_events() -> anyhow::Result<()> {
        common::failure::capture_pod_logs(LOGS);
        let path = common::failure::result_path("collector.json")?;
        let mut report = json!({});
        let result = exercise(&mut report).await;
        std::fs::write(path, serde_json::to_vec_pretty(&report)?)?;
        result
    }
}

async fn store(
    cluster: &Cluster,
    namespace: &str,
    secret: &str,
    [access, password]: [&str; 2],
) -> Result<Objects> {
    let read = async |key: &str| common::secret_key(&cluster.client, namespace, secret, key).await;
    let (id, key) = tokio::try_join!(read(access), read(password))?;
    let credentials =
        json!({"ACCESS_KEY_ID":str::from_utf8(&id)?,"ACCESS_SECRET_KEY":str::from_utf8(&key)?});
    let url = url::Url::parse(&format!("http://{}", cluster.outputs.object_store_address))?;
    Ok(s3(
        &url.into(),
        LOGS,
        &credentials.to_string(),
        Duration::from_secs(10),
        |ip| ip.is_loopback(),
    )
    .ok()
    .context("open log store")?
    .store)
}

async fn keys(reader: &Objects) -> Result<BTreeSet<String>> {
    reader
        .list(Some(&ObjectPath::new("logs")?))
        .map_ok(|item| item.location.to_string())
        .try_collect()
        .await
        .map_err(|e| anyhow::anyhow!("list archive: {:?}", e.type_()))
}

async fn refusals(writer: &Objects, key: &str, report: &mut Value) -> Result<()> {
    use ObjectErrorType::{AccessDenied, Other};
    let path = ObjectPath::new(key)?;
    let get = writer.get(&path).await.err().map(|e| e.type_());
    let list = writer
        .list(Some(&ObjectPath::new("logs")?))
        .try_next()
        .await
        .err()
        .map(|e| e.type_());
    let delete = writer.delete(&path).await.err().map(|e| e.type_());
    let outcome = |error: Option<ObjectErrorType>| {
        error.map_or_else(|| "allowed".into(), |e| format!("{e:?}"))
    };
    report["writer_refusals"] =
        json!({"get":outcome(get),"list":outcome(list),"delete":outcome(delete)});
    // wamn-81dt0: object_store can classify a denied listing as Other.
    ensure!(
        get == Some(AccessDenied)
            && delete == Some(AccessDenied)
            && matches!(list, Some(AccessDenied | Other)),
        "unexpected writer access"
    );
    Ok(())
}

struct Event {
    source: Value,
    row: Value,
}

fn source(pod: &Pod, container: &str, cluster: &str) -> Result<Value> {
    ensure!(
        pod.spec
            .as_ref()
            .context("pod spec")?
            .containers
            .iter()
            .any(|c| c.name == container),
        "missing source container"
    );
    Ok(
        json!({"namespace":pod.namespace().context("pod namespace")?,"pod":pod.name_any(),"container":container,"cluster":cluster}),
    )
}

async fn product_events(app: &App, cluster: &str) -> Result<[Event; 2]> {
    let env = &app.env;
    let id = Uuid::now_v7().to_string();
    let widget = app
        .routes
        .create("create", "create", &id, "standard")
        .await?;
    let batch = app
        .routes
        .record_batch(
            "batch",
            "batch",
            &[(widget["value"]["id"].as_str().context("widget id")?, "2")],
        )
        .await?;
    ensure!(batch.get("value").is_some(), "widget batch failed");
    let org = env.org.name.as_str();
    let client = &env.org.cluster.client;
    let name = wamn_registry::name::control_resource(&env.org.name);
    let control = Api::<Pod>::namespaced(client.clone(), org)
        .list(&ListParams::default().labels(&format!("app.kubernetes.io/name={name}")))
        .await?
        .items
        .into_iter()
        .find(host::ready)
        .context("ready control pod")?;
    let hosts = host::host_pods(env).await?;
    let find = async |pods: &[Pod], container: &str| {
        until(WAIT, container, async || {
            for pod in pods {
                let api =
                    Api::<Pod>::namespaced(client.clone(), &pod.namespace().context("namespace")?);
                let lines = api
                    .logs(
                        &pod.name_any(),
                        &LogParams {
                            container: Some(container.into()),
                            ..Default::default()
                        },
                    )
                    .await?;
                for row in lines
                    .lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                {
                    if row["event_id"].is_string()
                        && if container == "host" {
                            row["audience"] == "application"
                                && row["app"] == FIXTURE
                                && row["origin"] == "guest"
                                && row["message"] == "Recording widget batch"
                        } else {
                            row["audience"] == "platform"
                        }
                    {
                        return Ok(Some(Event {
                            source: source(pod, container, cluster)?,
                            row,
                        }));
                    }
                }
            }
            Ok(None)
        })
        .await
    };
    Ok([
        find(&hosts, "host").await?,
        find(&[control], "control").await?,
    ])
}

// BODY_LIMIT is private. Ask the encoder for its accepted prefix, then emit
// complete bodies of that size. Each byte needs six bytes in the JSON line.
fn full_event() -> Result<Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    let layer = JsonLayer {
        service: "collector-test",
        writer: move |line| tx.send(line).unwrap(),
    };
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    let send = |size, details: &Value| -> Result<Value> {
        let request = vec![1; size];
        let response = vec![2; size];
        let context = LogContext {
            connection: Some(Connection {
                connection_id: Some("collector"),
                log_payload: true,
                request_body: Body::Complete(&request),
                response_body: Body::Complete(&response),
            }),
            ..Default::default()
        };
        emit(
            Severity::Error,
            &context,
            &"\u{3}".repeat(MESSAGE_LIMIT),
            details.as_object().context("details")?,
        );
        Ok(serde_json::from_slice(&rx.try_recv()?)?)
    };
    let mut size = FIELDS_LIMIT;
    loop {
        let sample = send(size, &json!({}))?;
        let accepted = sample["request_body"]
            .as_str()
            .context("encoded body")?
            .len();
        if accepted < size {
            size = accepted;
            break;
        }
        size *= 2;
    }
    let sample = send(size, &json!({"details":"\\".repeat(FIELDS_LIMIT)}))?;
    let fields: Value =
        serde_json::from_str(sample["fields_json"].as_str().context("encoded fields")?)?;
    let event = send(size, &json!({"details":fields["details"]}))?;
    ensure!(
        event["truncated"].is_null()
            && event["fields_json"]
                .as_str()
                .is_some_and(|s| s.len() == FIELDS_LIMIT),
        "full fixture did not fill the fields budget exactly"
    );
    Ok(event)
}

async fn exercise(report: &mut Value) -> Result<()> {
    let initial = Cluster::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).await?;
    let reader = store(
        &initial,
        "hosts",
        "wamn-object-store",
        ["access-key", "secret-key"],
    )
    .await?;
    let writer = store(&initial, LOGS, LOGS_WRITER, WRITER_KEYS).await?;
    let seen = keys(&reader).await?;
    let app = App::prepare(&host::fixture(), FIXTURE).await?;
    let cluster = &app.env.org.cluster;
    let client = &cluster.client;
    let settings = Api::<ConfigMap>::namespaced(client.clone(), LOGS)
        .get("wamn-logs-environment")
        .await?
        .data
        .context("collector settings")?;
    let name = settings.get("CLUSTER").context("collector cluster")?;
    let upload = Duration::from_secs(
        settings["UPLOAD_TIMEOUT"]
            .strip_suffix('s')
            .context("upload timeout in seconds")?
            .parse()?,
    );
    let [host, control] = product_events(&app, name).await?;
    let image =
        common::probe_image(client, PLATFORM, common::cluster_support::SYSTEM_CLUSTER).await?;
    let host_pattern = wamn_registry::name::host_deployment_name("*") + "_*--*_";
    let container = SOURCES
        .lines()
        .find_map(|line| line.strip_prefix(&host_pattern))
        .context("host source")?;
    let pod = wamn_registry::name::host_deployment_name(&format!("collector-{}", Uuid::new_v4()));
    let selected = Api::<Pod>::namespaced(client.clone(), &app.env.namespace());
    let outside = Api::<Pod>::namespaced(client.clone(), OUTSIDE);
    selected
        .create(
            &PostParams::default(),
            &fixture(&pod, &image, container, true)?,
        )
        .await?;
    let result = async {
        let real = ready(&selected, &pod).await?;
        let node = real
            .spec
            .as_ref()
            .and_then(|s| s.node_name.as_deref())
            .context("fixture node")?;
        let mut other = fixture(&pod, &image, container, false)?;
        other.spec.as_mut().context("pod spec")?.node_name = Some(node.into());
        outside.create(&PostParams::default(), &other).await?;
        let result = async {
            ready(&outside, &pod).await?;
            let identity = source(&real, container, name)?;
            let [plain, forged] = markers(
                &selected,
                &outside,
                &pod,
                container,
                &identity,
                &app.env.triple,
            )
            .await?;
            let mut archive = Archive {
                seen,
                ..Archive::default()
            };
            let markers = [host, control, plain, forged];
            // Tail must have opened the file before its first rotation.
            archive.poll(&reader, &markers, &pod, upload).await?;
            let key = archive
                .marker_key
                .as_deref()
                .context("missing marker object")?;
            let access = refusals(&writer, key, report).await;
            let full = Event {
                source: identity,
                row: full_event()?,
            };
            let collector = collector_id(client, node).await?;
            archive.full_line =
                rotate(client, &selected, &real, container, node, &full.row, report).await?;
            let [host, control, plain, forged] = markers;
            let events = [host, control, plain, forged, full];
            let result = archive.poll(&reader, &events, &pod, upload).await;
            let memory = peak(node, &collector).await;
            if let Ok(bytes) = &memory {
                report["peak_memory_bytes"] = json!(bytes);
            }
            archive.record(&events[4].row, report, result.is_ok());
            result?;
            archive.check(report)?;
            access?;
            memory?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        outside.delete(&pod, &DeleteParams::default()).await?;
        result
    }
    .await;
    selected.delete(&pod, &DeleteParams::default()).await?;
    result
}

async fn markers(
    selected: &Api<Pod>,
    outside: &Api<Pod>,
    pod: &str,
    container: &str,
    identity: &Value,
    triple: &wamn_registry::Triple,
) -> Result<[Event; 2]> {
    let mut forged = json!({"schema_version":1,"service":"collector-test","severity":"warn","origin":"native",
                "audience":"application","org":"other-org","env":triple.env,"project":triple.project,"app":FIXTURE,
                "event_id":Uuid::now_v7(),"message":pod,
                "time":format!("{:.6}", k8s_openapi::jiff::Timestamp::now())});
    for field in identity.as_object().unwrap().keys() {
        forged[field] = json!("forged");
    }
    let plain = json!({"message":format!("plain-{pod}"),"severity":"info","audience":"platform"});
    let positive = format!("{}\n{forged}\n", plain["message"].as_str().unwrap());
    let wrong_ns = format!("namespace-{pod}\n");
    let wrong_container = format!("container-{pod}\n");
    tokio::try_join!(
        write(selected, pod, container, "markers", positive.as_bytes()),
        write(outside, pod, container, "markers", wrong_ns.as_bytes()),
        write(
            selected,
            pod,
            SIDECAR,
            "markers",
            wrong_container.as_bytes()
        )
    )?;
    for (api, c, text) in [
        (selected, container, positive),
        (outside, container, wrong_ns),
        (selected, SIDECAR, wrong_container),
    ] {
        until(WAIT, "fixture output", async || {
            let lines = api
                .logs(
                    pod,
                    &LogParams {
                        container: Some(c.into()),
                        ..Default::default()
                    },
                )
                .await?;
            Ok(lines.contains(&text).then_some(()))
        })
        .await?;
    }

    Ok([plain, forged].map(|row| Event {
        source: identity.clone(),
        row,
    }))
}

// Only the full event uses partial stdout lines. Padding goes to stderr in
// short, complete lines so its CRI fragments cannot count toward overlap.
fn fixture(pod: &str, image: &str, container: &str, selected: bool) -> Result<Pod> {
    let script = r#"
        wait_for() {
            local end=$((SECONDS + $2))
            while [[ ! -f $1 ]]; do
                (( SECONDS < end )) || exit 1
                sleep .1
            done
        }
        wait_for /tmp/markers 120
        cat /tmp/markers
        wait_for /tmp/event 600
        exec < /tmp/event
        read -r padding pieces bytes
        for ((i=0; i<padding; i++)); do printf '%08191d\n' "$i" >&2; done
        # Pace the write across two kubelet rotation checks.
        for ((i=0; i<pieces; i++)); do head -c "$bytes"; sleep 1; done
        cat
        touch /tmp/done
        exec tail -f /dev/null
    "#;
    let make = |name: &str| {
        json!({"image":image,"name":name,"command":["bash","-ec",script],
        "securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}}})
    };
    let mut containers = vec![make(container)];
    if selected {
        containers.push(make(SIDECAR));
    }
    Ok(serde_json::from_value(
        json!({"metadata":{"name":pod},"spec":{
        "automountServiceAccountToken":false,"restartPolicy":"Never","terminationGracePeriodSeconds":1,
        "securityContext":{"runAsNonRoot":true,"runAsUser":26,"runAsGroup":26,"seccompProfile":{"type":"RuntimeDefault"}},
        "containers":containers}}),
    )?)
}

async fn ready(api: &Api<Pod>, pod: &str) -> Result<Pod> {
    until(WAIT, "fixture ready", async || {
        let real = api.get(pod).await?;
        Ok(host::ready(&real).then_some(real))
    })
    .await
}

async fn write(api: &Api<Pod>, pod: &str, container: &str, file: &str, bytes: &[u8]) -> Result<()> {
    let params = AttachParams::default().container(container).stdin(true);
    let script = format!(
        "head -c {} > /tmp/input && test $(wc -c < /tmp/input) = {} && mv /tmp/input /tmp/{file}",
        bytes.len(),
        bytes.len()
    );
    timeout(WAIT, async {
        let mut process = api.exec(pod, ["bash", "-ec", &script], &params).await?;
        let status = process.take_status().context("fixture write status")?;
        process
            .stdin()
            .context("fixture input")?
            .write_all(bytes)
            .await?;
        process.join().await?;
        ensure!(
            status.await.and_then(|s| s.status).as_deref() == Some("Success"),
            "fixture write failed"
        );
        Ok(())
    })
    .await?
}

async fn node_output(node: &str, script: &str, arg: &str) -> Result<String> {
    let output = timeout(
        WAIT,
        Command::new("docker")
            .args([
                "exec", node, "bash", "-euo", "pipefail", "-c", script, "bash", arg,
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    ensure!(output.status.success(), "read node evidence on {node}");
    Ok(String::from_utf8(output.stdout)?)
}

async fn collector_id(client: &Client, node: &str) -> Result<String> {
    let pods = Api::<Pod>::namespaced(client.clone(), LOGS)
        .list(
            &ListParams::default()
                .fields(&format!("spec.nodeName={node}"))
                .labels(&format!("app.kubernetes.io/instance={LOGS}")),
        )
        .await?;
    let id = pods
        .items
        .iter()
        .find(|p| host::ready(p))
        .and_then(|p| p.status.as_ref())
        .and_then(|s| s.container_statuses.as_ref())
        .and_then(|cs| cs.first())
        .and_then(|c| c.container_id.as_deref())
        .and_then(|id| id.strip_prefix("containerd://"))
        .context("node collector container")?;
    Ok(id.into())
}

async fn peak(node: &str, id: &str) -> Result<u64> {
    let value = node_output(
        node,
        r#"find /sys/fs/cgroup -type d -name "*$1*" -exec cat '{}/memory.peak' \;"#,
        id,
    )
    .await?;
    Ok(value.trim().parse()?)
}

async fn rotate(
    client: &Client,
    api: &Api<Pod>,
    pod: &Pod,
    container: &str,
    node: &str,
    event: &Value,
    report: &mut Value,
) -> Result<String> {
    let request =
        hyper::Request::get(format!("/api/v1/nodes/{node}/proxy/configz")).body(Vec::new())?;
    let config: Value = client.request(request).await?;
    let settings = &config["kubeletconfig"];
    let size = settings["containerLogMaxSize"]
        .as_str()
        .context("containerLogMaxSize")?;
    let files = settings["containerLogMaxFiles"]
        .as_u64()
        .context("containerLogMaxFiles")?;
    let interval = &settings["containerLogMonitorInterval"];
    report["rotation"] = json!({"node":node,"containerLogMaxSize":size,"containerLogMaxFiles":files,"containerLogMonitorInterval":interval});
    let limit = if let Some(mib) = size.strip_suffix("Mi") {
        mib.parse::<usize>()? * 1024 * 1024
    } else {
        size.parse()?
    };
    let period: Duration = interval
        .as_str()
        .unwrap_or("10s")
        .parse::<k8s_openapi::jiff::SignedDuration>()?
        .try_into()?;
    let pieces = period.as_secs() * 2 + 2;
    // Leave room for CRI headers on each 8 KiB padding line.
    let padding = limit / (PADDING_LINE_BYTES + 64);
    let line = serde_json::to_string(event)?;
    report["event_bytes"] = json!(line.len());
    let mut input = format!(
        "{padding} {pieces} {}\n",
        line.len() / (usize::try_from(pieces)? + 1)
    )
    .into_bytes();
    input.extend_from_slice(line.as_bytes());
    input.push(b'\n');
    let name = pod.name_any();
    write(api, &name, container, "event", &input).await?;
    let params = AttachParams::default().container(container);
    common::exec(
        api,
        &name,
        &params,
        [
            "bash",
            "-ec",
            "until test -f /tmp/done; do (( SECONDS < 120 )) || exit 1; sleep .2; done",
        ],
    )
    .await?;
    let dir = format!(
        "/var/log/pods/{}_{name}_{}/{container}",
        pod.namespace().context("fixture namespace")?,
        pod.uid().context("fixture UID")?
    );
    let counts = node_output(
        node,
        r#"
        cd "$1"
        for f in *.log*; do
            if [[ $f == *.gz ]]; then gzip -dc "$f"; else cat "$f"; fi |
            awk -v file="$f" '$2=="stdout" && $3=="P" {n++} END {print file,n+0}'
        done
    "#,
        &dir,
    )
    .await?;
    let mut partials = json!({});
    let mut overlap = 0;
    for line in counts.lines() {
        let (file, n) = line.split_once(' ').context("CRI count")?;
        let n = n.parse::<usize>()?;
        partials[file] = json!(n);
        overlap += usize::from(n > 0);
    }
    report["cri_files"] = partials;
    report["overlap"] = json!(overlap > 1);
    Ok(line)
}

async fn download(reader: &Objects, key: &str) -> Result<Vec<u8>> {
    let object = reader
        .get(&ObjectPath::new(key)?)
        .await
        .map_err(|e| anyhow::anyhow!("read archive: {:?}", e.type_()))?;
    let bytes = object
        .bytes()
        .await
        .map_err(|e| anyhow::anyhow!("read object bytes: {:?}", ObjectError::from(e).type_()))?;
    let mut gzip = Command::new("gzip")
        .arg("-dc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = gzip.stdin.take().context("gzip input")?;
    let ((), output) = tokio::try_join!(
        async move { input.write_all(&bytes).await },
        gzip.wait_with_output()
    )?;
    ensure!(output.status.success(), "invalid gzip object");
    Ok(output.stdout)
}

fn routed(event: &Event, row: &Value, key: &str) -> Result<bool> {
    let expected = &event.row;
    let level = expected["severity"].as_str().context("severity")?;
    let days = RETENTION
        .lines()
        .filter_map(|s| s.split_once(' '))
        .find(|(s, _)| *s == level)
        .context("unknown severity")?
        .1;
    let scope = if expected["audience"] == "application" {
        let (org, _) = event.source["namespace"]
            .as_str()
            .and_then(|ns| ns.split_once("--"))
            .context("application namespace")?;
        if row["org"] != org {
            return Ok(false);
        }
        format!("apps/org={org}")
    } else {
        if row["org"] != expected["org"] {
            return Ok(false);
        }
        format!(
            "platform/cluster={}",
            event.source["cluster"].as_str().context("cluster")?
        )
    };
    let time = expected.get("time").unwrap_or(&row["time"]);
    let hour = time
        .as_str()
        .and_then(|s| s.get(..13))
        .context("event hour")?;
    let prefix = format!("logs/retention={days}d/{scope}/hour={hour}");
    Ok(key
        .rsplit_once('/')
        .is_some_and(|(parent, file)| parent == prefix && file.ends_with(".jsonl.gz"))
        && event
            .source
            .as_object()
            .unwrap()
            .iter()
            .all(|(k, v)| row[k] == *v)
        && ["audience", "severity", "message"]
            .iter()
            .all(|k| row[*k] == expected[*k])
        && row["time"] == *time)
}

fn content(expected: &Value, rows: &[Value]) -> Value {
    let mut differences = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        for (field, value) in expected.as_object().unwrap() {
            if row[field] != *value {
                let Some(want) = value.as_str().map(str::as_bytes) else {
                    differences
                        .push(json!({"copy":i,"field":field,"expected":value,"actual":row[field]}));
                    continue;
                };
                let got = row[field].as_str().unwrap_or_default().as_bytes();
                let first = want.iter().zip(got).take_while(|(a, b)| a == b).count();
                differences.push(json!({"copy":i,"field":field,"expected_bytes":want.len(),"actual_bytes":got.len(),"first_difference":first}));
            }
        }
        if row["truncated"] != expected["truncated"] {
            differences.push(json!({"copy":i,"field":"truncated","actual":row["truncated"]}));
        }
    }
    json!({"event_id":expected["event_id"],"copies":rows.len(),"missing":rows.is_empty(),
        "request_bytes":expected["request_body"].as_str().unwrap().len(),
        "response_bytes":expected["response_body"].as_str().unwrap().len(),
        "fields_bytes":expected["fields_json"].as_str().unwrap().len(),
        "message_bytes":expected["message"].as_str().unwrap().len(),
        "exact":rows.len()==1 && differences.is_empty(),"differences":differences})
}

#[derive(Default)]
struct Archive {
    seen: BTreeSet<String>,
    matches: [Option<bool>; 5],
    excluded: bool,
    marker_key: Option<String>,
    copies: Vec<Value>,
    full_line: String,
    pieces: Vec<Value>,
}

impl Archive {
    async fn poll(
        &mut self,
        reader: &Objects,
        events: &[Event],
        pod: &str,
        upload: Duration,
    ) -> Result<()> {
        let mut last = Instant::now();
        let negative = [format!("container-{pod}"), format!("namespace-{pod}")];
        timeout(upload * 5, async {
            loop {
                for key in keys(reader).await? {
                    if self.seen.contains(&key) {
                        continue;
                    }
                    let bytes = download(reader, &key)
                        .await
                        .with_context(|| format!("download archive object {key}"))?;
                    'records: for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                        let row: Value = serde_json::from_slice(line)
                            .with_context(|| format!("decode archive object {key}"))?;
                        self.excluded |= negative.iter().any(|text| row["message"] == *text);
                        for (i, event) in events.iter().enumerate() {
                            let found = match event.row.get("event_id") {
                                Some(id) => row["event_id"] == *id,
                                None => row["message"] == event.row["message"],
                            };
                            if found {
                                last = Instant::now();
                                self.matches[i] = Some(
                                    self.matches[i].unwrap_or(true) && routed(event, &row, &key)?,
                                );
                                if i == 2 {
                                    self.marker_key = Some(key.clone());
                                }
                                if i == 4 {
                                    self.copies.push(row);
                                }
                                continue 'records;
                            }
                        }
                        if let Some(full) = events.get(4)
                            && row["audience"] == "platform"
                            && row.get("event_id").is_none()
                            && row["pod"] == pod
                            && row["namespace"] == full.source["namespace"]
                            && row["container"] == full.source["container"]
                            && let Some(message) = row["message"].as_str()
                            && !message.is_empty()
                            // Skip numeric stderr padding before searching the full line.
                            && !(message.len() == PADDING_LINE_BYTES - 1 && message.bytes().all(|b| b.is_ascii_digit()))
                            && (message
                                .contains(full.row["event_id"].as_str().context("full event id")?)
                                || self.full_line.contains(message))
                        {
                            self.pieces.push(row);
                        }
                    }
                    self.seen.insert(key);
                }
                // After the full event allow a further upload interval for duplicates.
                if events.len() < self.matches.len() {
                    if self.marker_key.is_some() {
                        return Ok(());
                    }
                } else if self.matches.iter().all(Option::is_some) && last.elapsed() >= upload {
                    return Ok(());
                }
                sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .context("archive did not settle")?
    }

    fn record(&mut self, full: &Value, report: &mut Value, settled: bool) {
        report["content"] = content(full, &self.copies);
        // Platform text carries the CRI timestamp. Objects may arrive out of order.
        self.pieces
            .sort_by(|a, b| a["time"].as_str().cmp(&b["time"].as_str()));
        let messages = self.pieces.iter().filter_map(|row| row["message"].as_str());
        let lengths: Vec<_> = messages.clone().map(str::len).collect();
        let total = lengths.iter().sum::<usize>();
        let exact = total == self.full_line.len()
            && messages.flat_map(str::bytes).eq(self.full_line.bytes());
        report["content"]["platform_text"] = json!({
            "count": lengths.len(), "piece_bytes": lengths, "total_bytes": total, "exact": exact
        });
        report["outcome"] = json!(if !settled || report["content"]["exact"] != true {
            "fail"
        } else if report["overlap"] == true {
            "pass"
        } else {
            "inconclusive"
        });
        let [host, control, plain, conflict, full] = self.matches;
        report["archive"] = json!({"host":host,"control":control,"plain":plain,"conflict":conflict,"full":full,"excluded_seen":self.excluded});
    }

    fn check(&self, report: &Value) -> Result<()> {
        ensure!(
            report["content"]["exact"] == true,
            "full event missing, duplicated or changed"
        );
        ensure!(
            self.matches.iter().all(|ok| *ok == Some(true)),
            "missing event, incorrect archive partition or source"
        );
        ensure!(!self.excluded, "excluded output reached the archive");
        Ok(())
    }
}
