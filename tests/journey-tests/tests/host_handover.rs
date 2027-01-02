//! Public application reads across a platform rollout. Run each case alone.
mod common;
#[path = "host_handover/observe.rs"]
mod observe;
#[path = "host_handover/summary.rs"]
mod summary;

use std::fs::{self, File};
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use common::{
    App, CALLER_ROLE,
    cluster::Cluster,
    host::{FIXTURE, control_response, fixture, reapply},
};
use futures_util::{StreamExt as _, stream::FuturesUnordered};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::{Instant, interval, sleep, timeout};
use wamn_http_client::{HttpClient, HttpRequest};
use wamn_kubernetes::job::WORKER_JOB_DEADLINE;

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_RESULTS, env:WAMN_HANDOVER_BUNDLE",
    async fn one_host_pod_handover() -> anyhow::Result<()> {
        measure("one_host_pod_handover", 1).await
    }
}
common::journey! {
    "requires: cluster, bin:helm, env:WAMN_RESULTS, env:WAMN_HANDOVER_BUNDLE",
    async fn two_host_pods_handover() -> anyhow::Result<()> {
        measure("two_host_pods_handover", 2).await
    }
}

fn now() -> i64 {
    k8s_openapi::jiff::Timestamp::now().as_millisecond()
}

#[derive(Default, Serialize)]
struct Markers {
    load_start: i64,
    rollout_start: Option<i64>,
    rollout_end: Option<i64>,
    error: Option<String>,
    template_changes: Vec<Value>,
    exit: Value,
    template_changed: Option<i64>,
    settled: Option<i64>,
    load_end: i64,
}

async fn measure(case: &str, count: usize) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bundle = fs::canonicalize(std::env::var("WAMN_HANDOVER_BUNDLE")?)?;
    let dir = Path::new(&std::env::var("WAMN_RESULTS")?)
        .join("host-handover")
        .join(case);
    fs::create_dir_all(&dir)?;
    let mut app = App::prepare(&fixture(), FIXTURE).await?;
    reapply(&app.env, |file| file["host_pods"] = json!(count)).await?;
    let mut recorder =
        observe::Recorder::start(&app.env, count, File::create(dir.join("timeline.jsonl"))?)
            .await?;
    recorder
        .settle(&[], Some(&app.env))
        .await
        .context("after applying host count")?;

    let pin_log = File::create(dir.join("pin.log"))?;
    let mut pin = Command::new(&app.env.org.cluster.outputs.xtask);
    pin.current_dir(&root)
        .args(["journey-cluster", "--chart"])
        .arg(bundle)
        .kill_on_drop(true)
        .stdout(pin_log.try_clone()?)
        .stderr(pin_log);
    ensure!(
        recorder.during(pin.status()).await??.success(),
        "journey-cluster failed"
    );
    app.env.org.cluster = Cluster::load(&root).await?;
    recorder
        .settle(&[], Some(&app.env))
        .await
        .context("after pinning the second bundle")?;

    let env = &app.env;
    let response = control_response(
        &env.org,
        "api_service.create",
        json!({
            "project":env.triple.project,"env":env.triple.env,"name":"handover",
            "display_name":"handover","roles":[CALLER_ROLE],"lifetime_seconds":7200
        }),
    )
    .await?;
    ensure!(
        response.status().is_success(),
        "cannot create API service: {}",
        response.status()
    );
    let [mut service] =
        serde_json::from_slice::<[Value; 1]>(&common::response_body(response).await?)?;
    let Some(Value::String(token)) = service.pointer_mut("/value/token").map(Value::take) else {
        anyhow::bail!("missing API service token");
    };
    app.routes.bearer = token;
    let id = uuid::Uuid::now_v7().to_string();
    let created = app
        .routes
        .create(&id, &id, &id, "standard")
        .await
        .map_err(|_| anyhow::anyhow!("widget creation failed"))?;
    ensure!(
        created["value"]["id"] == id,
        "widget creation returned the wrong id"
    );

    let log = File::create(dir.join("rollout.log"))?;
    let mut command = Command::from(env.org.cluster.operator_command());
    command
        .args(["platform", "rollout"])
        .kill_on_drop(true)
        .stdout(log.try_clone()?)
        .stderr(log);
    let mut csv = File::create(dir.join("requests.csv"))?;
    writeln!(csv, "number,start_ms,status,success,timeout,latency_ms")?;
    let (mut markers, rows) = load(&app, &id, &mut csv, &mut recorder, &mut command).await?;
    recorder.events.sort_by_key(|event| event.time);
    summary::templates(&recorder.events, &mut markers);
    let report = summary::report(&recorder.events, &rows, &markers);
    if markers.error.is_none() {
        markers.error = validate(&report).err().map(|e| e.to_string());
    }
    fs::write(
        dir.join("markers.json"),
        serde_json::to_vec_pretty(&markers)?,
    )?;
    fs::write(
        dir.join("summary.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    if let Some(error) = markers.error {
        anyhow::bail!("{error}");
    }
    Ok(())
}

fn validate(report: &Value) -> Result<()> {
    ensure!(
        report["images_replaced"] == true,
        "old pod or image remains"
    );
    ensure!(
        report["host_count_changed"] == false,
        "Deployment replica count changed"
    );
    for phase in ["before", "during", "after"] {
        ensure!(
            report["latency_ms"][phase]["all"]["count"] != 0,
            "no reads in {phase}"
        );
    }
    Ok(())
}

async fn rollout(
    markers: &mut Markers,
    recorder: &mut observe::Recorder,
    command: &mut Command,
) -> Result<()> {
    let old = recorder.pod_ids();
    let baseline = Duration::from_secs(120);
    recorder.during(sleep(baseline)).await?;
    markers.rollout_start = Some(now());
    let deadline = Duration::from_mins(20) + WORKER_JOB_DEADLINE;
    markers.exit = match recorder.during(timeout(deadline, command.status())).await? {
        Ok(Ok(status)) => json!(status.code()),
        Ok(Err(error)) => json!(error.to_string()),
        Err(_) => json!("timeout"),
    };
    markers.rollout_end = Some(now());
    if markers.exit == 0 {
        markers.settled = Some(recorder.settle(&old, None).await?);
    }
    recorder.during(sleep(baseline)).await?;
    ensure!(
        markers.exit == 0,
        "platform rollout failed: {}",
        markers.exit
    );
    Ok(())
}

#[derive(Serialize)]
struct Read {
    number: usize,
    start_ms: i64,
    status: String,
    success: bool,
    timeout: bool,
    latency_ms: u128,
}

async fn load(
    app: &App,
    id: &str,
    csv: &mut File,
    recorder: &mut observe::Recorder,
    command: &mut Command,
) -> Result<(Markers, Vec<Read>)> {
    // HttpClient disables Hyper's retries and limits only idle connections.
    let client = HttpClient::builder(Duration::from_secs(70)).build()?;
    let mut url = url::Url::parse(&format!("{}/widget/list", app.routes.endpoint))?;
    url.query_pairs_mut().append_pair("selector", "{}");
    let request = |number| {
        let request = client
            .request(hyper::Method::GET, url.as_str())
            .header("Host", &app.routes.host)
            .header("Connection", "close")
            .bearer_auth(&app.routes.bearer);
        read(number, request, id)
    };
    let initial = request(0).await;
    ensure!(
        initial.success,
        "initial widget read failed (status {})",
        initial.status
    );

    let mut ticks = interval(Duration::from_millis(100));
    let mut pending = FuturesUnordered::new();
    let mut rows = Vec::new();
    let mut number = 0;
    let mut markers = Markers {
        load_start: now(),
        ..Markers::default()
    };
    let mut record = |row: Read| {
        let saved = writeln!(
            csv,
            "{},{},{},{},{},{}",
            row.number, row.start_ms, row.status, row.success, row.timeout, row.latency_ms
        );
        rows.push(row);
        saved.context("write requests.csv")
    };
    let mut result = {
        let run = rollout(&mut markers, recorder, command);
        tokio::pin!(run);
        loop {
            tokio::select! {
                outcome = &mut run => break outcome,
                _ = ticks.tick() => {
                    number += 1;
                    pending.push(request(number));
                }
                Some(row) = pending.next(), if !pending.is_empty() => {
                    if let Err(error)=record(row){break Err(error);}
                }
            }
        }
    };
    markers.load_end = now();
    while let Some(row) = pending.next().await {
        result = result.and(record(row));
    }
    markers.error = result.err().map(|error| format!("{error:#}"));
    rows.sort_unstable_by_key(|r| (r.start_ms, r.number));
    Ok((markers, rows))
}

async fn read(number: usize, request: HttpRequest, id: &str) -> Read {
    let start_ms = now();
    let start = Instant::now();
    let result = async {
        let response = request.send().await?;
        anyhow::Ok((response.status(), common::response_body(response).await?))
    }
    .await;
    let latency_ms = start.elapsed().as_millis();
    let (status, success) = match result {
        Ok((status, body)) => {
            let success = status == hyper::StatusCode::OK
                && serde_json::from_slice::<[Value; 1]>(&body).is_ok_and(|[answer]| {
                    answer["value"]["rows"]
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|row| row["id"] == id))
                });
            (status.as_u16().to_string(), success)
        }
        Err(error) => (classify(error.as_ref()).to_owned(), false),
    };
    Read {
        number,
        start_ms,
        timeout: status == "timeout",
        status,
        success,
        latency_ms,
    }
}

fn classify(mut error: &(dyn std::error::Error + 'static)) -> &'static str {
    loop {
        if error.is::<tokio::time::error::Elapsed>() {
            return "timeout";
        }
        if error
            .downcast_ref::<hyper_util::client::legacy::Error>()
            .is_some_and(hyper_util::client::legacy::Error::is_connect)
        {
            return "connect";
        }
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset)
        {
            return "reset";
        }
        let Some(source) = error.source() else {
            return "other";
        };
        error = source;
    }
}
