use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use http_body_util::{BodyExt as _, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::process::Command;
use wamn_routes::read_query::decode_read_query;

const API: &str = "/p/wamn-inventory/api";
const QUANTITY: &str = "2.500";
const STEP_MS: i64 = 360;
const FIRST_BURST_MS: i64 = 5 * STEP_MS;
const COOLDOWN_MS: i64 = 110;
const LATE_REPLY_MS: u64 = 450;

struct Exchange {
    row: usize,
    posting_time: Option<DateTime<Utc>>,
    received: DateTime<Utc>,
    replied: DateTime<Utc>,
    completed: bool,
}

struct Row {
    version: i32,
    location: &'static str,
    status: i32,
    quantity: String,
    needs_read: bool,
}

impl Row {
    fn value(&self, index: usize) -> Value {
        json!({
            "id": index.to_string(), "cursor": index.to_string(), "facility_id": "facility",
            "row_version": self.version, "location_id": self.location, "status_id": self.status,
            "quantity": self.quantity,
        })
    }
}

struct Observed {
    rows: [Row; 4],
    request_ids: HashSet<String>,
    operations: BTreeMap<&'static str, u64>,
    refusals: BTreeMap<&'static str, u64>,
    in_flight: usize,
    peak: usize,
    exchanges: Vec<Exchange>,
    first_received: Option<DateTime<Utc>>,
    delayed_reply: bool,
    stale_reread: bool,
    unknown_reread: bool,
    valid: bool,
    stale: bool,
    lost_result: bool,
    unauthorized: bool,
}

impl Observed {
    fn new() -> Self {
        Self {
            rows: std::array::from_fn(|_| Row {
                version: 1, location: "a", status: 1, quantity: QUANTITY.into(), needs_read: false,
            }),
            request_ids: HashSet::new(),
            operations: BTreeMap::new(),
            refusals: BTreeMap::new(),
            in_flight: 0,
            peak: 0,
            exchanges: Vec::new(),
            first_received: None,
            delayed_reply: false,
            stale_reread: false,
            unknown_reread: false,
            valid: true,
            stale: false,
            lost_result: false,
            unauthorized: false,
        }
    }

    fn post(
        &mut self,
        operation: &'static str,
        input: &Value,
        index: usize,
        occurred_at: Option<DateTime<Utc>>,
    ) -> (StatusCode, Value) {
        let key = input["request_id"].as_str().unwrap_or_default();
        let posting = &input["value"];
        let line = &posting["line"][0];
        self.valid &= occurred_at.is_some_and(|time| time <= chrono::Utc::now())
            && uuid::Uuid::parse_str(key).is_ok()
            && input["request_id"] == posting["idempotency_key"]
            && self.request_ids.insert(key.into())
            && posting["line"].as_array().is_some_and(|lines| lines.len() == 1);
        let row = &mut self.rows[index];
        self.valid &= !row.needs_read && line["expected_row_version"] == row.version;
        if index != 0 {
            *self.refusals.entry("invalid_input").or_default() += 1;
            return (StatusCode::OK, json!([{"error": {"code": "invalid_input"}}]));
        }
        match operation {
            "move" if !self.stale => {
                self.stale = true;
                row.version += 1;
                row.needs_read = true;
                *self.refusals.entry("stale_revision").or_default() += 1;
                return (StatusCode::OK, json!([{"error": {"code": "stale_revision"}}]));
            }
            "move" => {
                let next = if row.location == "a" { "b" } else { "a" };
                self.valid &= line["dst_location_id"] == next;
                row.location = next;
            }
            "adjust" => {
                let Some(target) = line["target_quantity"].as_str() else {
                    self.valid = false;
                    return (StatusCode::BAD_REQUEST, Value::Null);
                };
                self.valid &= posting["reason_id"] == 2;
                row.quantity = target.into();
                if !self.lost_result {
                    self.lost_result = true;
                    row.needs_read = true;
                    row.version += 1;
                    return (StatusCode::SERVICE_UNAVAILABLE, Value::Null);
                }
            }
            "status" if !self.unauthorized => {
                self.unauthorized = true;
                return (StatusCode::UNAUTHORIZED, Value::Null);
            }
            "status" => {
                let next = if row.status == 1 { 2 } else { 1 };
                self.valid &= line["dst_status_id"] == next && posting["reason_id"] == 2;
                row.status = next;
            }
            _ => unreachable!("the stub accepts three posting operations"),
        }
        row.version += 1;
        (StatusCode::OK, json!([{"value": {"inventory": [row.value(index)]}}]))
    }
}

fn row_index(value: &Value) -> Option<usize> {
    value.as_str()?.parse::<usize>().ok().filter(|index| *index < 4)
}

fn reply(status: StatusCode, value: &Value) -> Response<Full<Bytes>> {
    Response::builder().status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(serde_json::to_vec(value).unwrap()))).unwrap()
}

async fn answer(request: Request<Incoming>, observed: Arc<Mutex<Observed>>) -> Response<Full<Bytes>> {
    let path = request.uri().path().strip_prefix(API).unwrap_or("");
    let query = decode_read_query(request.uri().query().unwrap_or_default()).unwrap();
    let operation = match (request.method(), path) {
        (&Method::GET, "/inventory/current") if query.contains_key("id") => "current_read",
        (&Method::POST, "/inventory/move") => "move",
        (&Method::POST, "/inventory/adjust") => "adjust",
        (&Method::POST, "/inventory/status-change") => "status",
        (&Method::GET, path) => {
            let value = match path {
                "/inventory/current" => {
                    let first = query.get("after_cursor").and_then(row_index).map_or(0, |last| last + 1);
                    let observed = observed.lock().unwrap();
                    let rows = observed.rows.iter().enumerate().skip(first).take(2)
                        .map(|(index, row)| row.value(index)).collect::<Vec<_>>();
                    json!({"rows": rows})
                }
                "/inventory_status/query" => json!({"item": [
                    {"id": 1, "code": "active", "active": true, "usable": true, "move": true, "adjust": true, "status_change": true},
                    {"id": 2, "code": "defective", "active": true, "usable": true, "move": true, "adjust": true, "status_change": true},
                    {"id": 3, "code": "closed", "active": false, "usable": false, "move": false, "adjust": false, "status_change": false}
                ]}),
                "/location_status/query" => json!({"item": [
                    {"id": 1, "code": "active"}, {"id": 2, "code": "inactive"}
                ]}),
                "/location/query" => json!({"item": [
                    {"id": "a", "facility_id": "facility", "status_id": 1},
                    {"id": "b", "facility_id": "facility", "status_id": 1},
                    {"id": "c", "facility_id": "facility", "status_id": 2},
                    {"id": "d", "facility_id": "other", "status_id": 1}
                ]}),
                "/inv_trx_reason/query" => json!({"item": [
                    {"id": 1, "code": "inactive", "active": false},
                    {"id": 2, "code": "correction", "active": true}
                ]}),
                _ => return reply(StatusCode::NOT_FOUND, &Value::Null),
            };
            return reply(StatusCode::OK, &json!([{"value": value}]));
        }
        _ => return reply(StatusCode::NOT_FOUND, &Value::Null),
    };

    let received = Utc::now();
    let delay = {
        let mut state = observed.lock().unwrap();
        state.in_flight += 1;
        state.peak = state.peak.max(state.in_flight);
        *state.operations.entry(operation).or_default() += 1;
        if let Some(first_received) = state.first_received {
            let next_burst = received - first_received
                > TimeDelta::milliseconds(FIRST_BURST_MS + COOLDOWN_MS / 2);
            if next_burst && !state.delayed_reply {
                state.delayed_reply = true;
                Duration::from_millis(LATE_REPLY_MS)
            } else {
                Duration::from_millis(3)
            }
        } else {
            // The first move returns the only stale_revision refusal after step one ends.
            state.first_received = Some(received);
            Duration::from_millis(LATE_REPLY_MS)
        }
    };
    tokio::time::sleep(delay).await;

    let (row, posting_time, status, value) = if operation == "current_read" {
        let index = row_index(&query["id"]).unwrap();
        let mut state = observed.lock().unwrap();
        if state.rows[index].needs_read {
            if state.lost_result {
                state.unknown_reread = true;
            } else {
                state.stale_reread = true;
            }
        }
        state.rows[index].needs_read = false;
        (index, None, StatusCode::OK, json!([{"value": {"rows": [state.rows[index].value(index)]}}]))
    } else {
        let body = request.into_body().collect().await.unwrap().to_bytes();
        let input: Value = serde_json::from_slice(&body).expect("posting must contain JSON");
        let input = &input[0];
        let posting = &input["value"];
        let index = row_index(&posting["line"][0]["inventory_id"]).expect("posting must identify a row");
        let posting_time = posting["occurred_at"].as_str().and_then(|text| text.parse().ok());
        let (status, value) = observed.lock().unwrap().post(operation, input, index, posting_time);
        (index, posting_time, status, value)
    };
    {
        let mut state = observed.lock().unwrap();
        state.exchanges.push(Exchange {
            row,
            posting_time,
            received,
            replied: Utc::now(),
            completed: status.is_success() && value[0].get("value").is_some(),
        });
        state.in_flight -= 1;
    }
    reply(status, &value)
}

fn timestamp(value: &Value) -> DateTime<Utc> {
    value.as_str().unwrap().parse().unwrap()
}

fn assert_window_count(
    events: impl Iterator<Item = DateTime<Utc>>,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
    reported: u64,
) {
    // Loopback event timestamps include propagation and HTTP processing on one side.
    let tolerance = TimeDelta::milliseconds(8);
    let mut inside = 0;
    let mut possible = 0;
    for at in events {
        inside += u64::from(at >= from + tolerance && at < until - tolerance);
        possible += u64::from(at >= from - tolerance && at < until + tolerance);
    }
    assert!(inside <= reported && reported <= possible, "{reported} outside {inside}..={possible}");
}

fn server_peak<'a>(exchanges: impl Iterator<Item = &'a Exchange> + Clone) -> usize {
    exchanges.clone()
        .map(|exchange| {
            let at = exchange.received;
            exchanges.clone().filter(|other| other.received <= at && at < other.replied).count()
        })
        .max()
        .unwrap_or(0)
}

fn assert_held_workers(
    exchanges: &[Exchange],
    from: DateTime<Utc>,
    until: DateTime<Utc>,
    worker_maximum: usize,
    workers_before_hold: usize,
    workers_held: usize,
) {
    let worker = |exchange: &Exchange| exchange.row % worker_maximum;
    let mut outstanding = HashSet::new();
    for exchange in exchanges {
        let worker = worker(exchange);
        if worker >= workers_held && exchange.received < from && from < exchange.replied {
            assert!(outstanding.insert(worker), "retired worker {worker} had two outstanding requests");
        }
    }

    let during_hold = exchanges.iter().filter(|exchange| (from..until).contains(&exchange.received));
    let mut senders = HashSet::new();
    for exchange in during_hold.clone() {
        let worker = worker(exchange);
        if worker < workers_held {
            senders.insert(worker);
            continue;
        }
        assert!(worker < workers_before_hold, "inactive worker {worker} sent a request");
        assert!(exchange.posting_time.is_none_or(|time| time < from), "retired worker {worker} prepared a new posting");
        // A read carries no client timestamp. Its first late arrival can be the worker's outstanding call.
        assert!(outstanding.insert(worker), "retired worker {worker} sent a second request during the hold");
    }
    assert_eq!(senders.len(), workers_held);
    assert_eq!(server_peak(during_hold.filter(|exchange| worker(exchange) < workers_held)), workers_held);
}

#[tokio::test]
async fn inventory_bench_cli_drains_reports_and_recovers_against_local_http() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}{API}", listener.local_addr()?);
    let observed = Arc::new(Mutex::new(Observed::new()));
    let server_state = Arc::clone(&observed);
    let server = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let observed = Arc::clone(&server_state);
            tokio::spawn(async move {
                let service = service_fn(move |request| {
                    let observed = Arc::clone(&observed);
                    async move { Ok::<_, Infallible>(answer(request, observed).await) }
                });
                let _ = http1::Builder::new().serve_connection(TokioIo::new(socket), service).await;
            });
        }
    });

    let temp = tempfile::tempdir()?;
    let config = temp.path().join("config.yaml");
    let results = temp.path().join("results");
    std::fs::write(&config, format!(
        "bursts: [{FIRST_BURST_MS}ms, {STEP_MS}ms]\nstep: {STEP_MS}ms\ncooldown: {COOLDOWN_MS}ms\nworkers: {{maximum: 8}}\nclients: 2\nbreak: {{error_share: 0.2, throughput_gain: 0, p95: 10s}}\nadjust: {{targets: ['1.2500', '3.7500']}}\n",
    ))?;
    let command = |config: &Path, out: &Path| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_xtask"));
        command.args(["inventory-bench", "--app-url", &url, "--protocol", "http/1.1", "--stream-limit", "1"])
            .arg("--config").arg(config).arg("--out").arg(out)
            .env_clear().env("WAMN_TOKEN", "local-placeholder").kill_on_drop(true);
        command
    };
    let blocked = temp.path().join("blocked");
    std::fs::create_dir_all(blocked.join("report.json"))?;
    let blocked_output = tokio::time::timeout(Duration::from_secs(20), command(&config, &blocked).output()).await??;
    assert!(!blocked_output.status.success());
    assert!(observed.lock().unwrap().first_received.is_none());

    let short_config = temp.path().join("short.yaml");
    std::fs::write(&short_config, format!(
        "bursts: [{STEP_MS}ms]\ncooldown: 0s\nworkers: {{maximum: 8}}\n",
    ))?;
    let closed_stdout = temp.path().join("closed-stdout");
    let (reader, writer) = std::io::pipe()?;
    drop(reader);
    let closed_child = command(&short_config, &closed_stdout)
        .stdout(writer)
        .stderr(Stdio::piped())
        .spawn()?;
    let closed_output = tokio::time::timeout(Duration::from_secs(20), closed_child.wait_with_output()).await??;
    assert!(!closed_output.status.success());
    let saved: Value = serde_json::from_slice(&std::fs::read(closed_stdout.join("report.json"))?)?;
    assert_eq!(saved["worker_reduction"]["effective_maximum"], 4);
    *observed.lock().unwrap() = Observed::new();

    let output = tokio::time::timeout(Duration::from_secs(20), command(&config, &results).output()).await??;
    server.abort();
    assert!(output.status.success(), "inventory-bench failed: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = std::str::from_utf8(&output.stdout)?;
    let report: Value = serde_json::from_slice(&std::fs::read(results.join("report.json"))?)?;
    assert_eq!(report["app_url"], url);
    assert_eq!(report["protocol"], "http/1.1");
    assert_eq!(report["stream_limit"], 1);
    assert_eq!(report["config"]["workers"]["maximum"], 4);
    assert_eq!(report["worker_reduction"]["requested_maximum"], 8);
    assert!(stdout.contains("Reduced worker maximum from 8 to 4"));

    let bursts = report["bursts"].as_array().unwrap();
    let first = bursts[0]["steps"].as_array().unwrap();
    let second = bursts[1]["steps"].as_array().unwrap();
    let workers: Vec<_> = first.iter().map(|step| step["workers"].as_u64().unwrap()).collect();
    assert_eq!(workers, [1, 2, 4, 1, 1]);
    assert_eq!(bursts[0]["hold"]["breaking_step"], 3);
    assert_eq!(bursts[0]["hold"]["workers_held"], 1);
    assert_eq!(bursts[0]["hold"]["rules"], json!(["error_share"]));
    assert_eq!(second[0]["workers"], workers[0]);
    let cooldown = TimeDelta::milliseconds(COOLDOWN_MS);
    assert!(timestamp(&bursts[1]["start"]) - timestamp(&bursts[0]["end"]) >= cooldown);
    assert!(timestamp(&report["end"]) - timestamp(&bursts[1]["end"]) >= cooldown);

    let mut sent = 0;
    let mut outcomes = 0;
    let mut unknown = 0;
    let mut unauthorized = 0;
    let mut transport = 0;
    let mut header_only = 0;
    let mut refusals = BTreeMap::new();
    let mut operations = BTreeMap::new();
    let peak = first[2]["highest_in_flight"].as_u64().unwrap();
    assert_eq!(peak, workers[2]);
    assert_eq!(first[2]["client_capped"], false);
    for step in first.iter().chain(second) {
        let count = step["completed"].as_u64().unwrap();
        let duration = step["duration_seconds"].as_f64().unwrap();
        assert!((step["requests_per_second"].as_f64().unwrap() - count as f64 / duration).abs() < 1e-9);
        sent += step["requests_sent"].as_u64().unwrap();
        outcomes += count;
        unknown += step["unknown_results"].as_u64().unwrap();
        transport += step["transport_errors"].as_u64().unwrap();
        unauthorized += step["http_401"].as_u64().unwrap();
        header_only += step["header_only_status_replies"].as_u64().unwrap();
        assert!(step["session_resends"].is_null());
        for (code, count) in step["refused_by_code"].as_object().unwrap() {
            *refusals.entry(code.as_str()).or_insert(0) += count.as_u64().unwrap();
        }
        for (operation, series) in step["operations"].as_object().unwrap() {
            let count = series["count"].as_u64().unwrap();
            *operations.entry(operation.as_str()).or_insert(0) += count;
            if count > 0 {
                assert!(series["p50_ms"].as_f64().unwrap() > 0.0);
            }
        }
    }
    let observed = observed.lock().unwrap();
    assert!(observed.valid);
    assert!(observed.stale_reread && observed.unknown_reread);
    assert_eq!(observed.in_flight, 0);
    assert_eq!(peak as usize, observed.peak);
    assert_eq!(operations, observed.operations);
    assert_eq!(refusals, observed.refusals);
    assert_eq!(unknown, u64::from(observed.lost_result));
    assert_eq!(unauthorized, u64::from(observed.unauthorized));
    assert_eq!(transport, unauthorized);
    assert_eq!(header_only, unauthorized + u64::from(observed.lost_result));
    assert!(report["status_latency_note"].as_str().unwrap().contains("response headers"));
    assert_eq!(sent, outcomes + unknown + transport + refusals.values().sum::<u64>());
    assert_eq!(sent, operations.values().sum::<u64>());

    let exchanges = &observed.exchanges;
    let step_length = TimeDelta::milliseconds(STEP_MS);
    let delayed_move = exchanges.iter().min_by_key(|exchange| exchange.received).unwrap();
    let first_boundary = timestamp(&first[0]["end"]);
    assert!(delayed_move.received < first_boundary);
    assert!((first_boundary..timestamp(&first[1]["end"])).contains(&delayed_move.replied));
    assert!(first[0]["refused_by_code"].get("stale_revision").is_none());
    assert_eq!(first[1]["refused_by_code"]["stale_revision"], 1);

    for burst in bursts {
        let burst_start = timestamp(&burst["start"]);
        for (index, step) in burst["steps"].as_array().unwrap().iter().enumerate() {
            let start = burst_start + step_length * i32::try_from(index)?;
            let send_end = start + step_length;
            let end = timestamp(&step["end"]);
            assert_eq!(timestamp(&step["start"]), start);
            assert_eq!(step["send_window_seconds"].as_f64().unwrap(), STEP_MS as f64 / 1_000.0);
            let drain = step["drain_seconds"].as_f64().unwrap();
            assert!((drain - (end - send_end).as_seconds_f64()).abs() < 1e-9);
            let elapsed = step["duration_seconds"].as_f64().unwrap();
            assert!((elapsed - (end - start).as_seconds_f64()).abs() < 1e-9);
            assert_window_count(exchanges.iter().map(|exchange| exchange.received),
                start, send_end, step["requests_sent"].as_u64().unwrap());
            assert_window_count(exchanges.iter().map(|exchange| exchange.replied),
                start, end, step["operations"].as_object().unwrap().values()
                    .map(|operation| operation["count"].as_u64().unwrap()).sum());
            assert_window_count(exchanges.iter().filter(|exchange| exchange.completed).map(|exchange| exchange.replied),
                start, end, step["completed"].as_u64().unwrap());
        }
    }
    let first_start = timestamp(&bursts[0]["start"]);
    let held_from = first_start + step_length * 3;
    let held_until = first_start + TimeDelta::milliseconds(FIRST_BURST_MS);
    assert_held_workers(
        exchanges,
        held_from,
        held_until,
        usize::try_from(report["config"]["workers"]["maximum"].as_u64().unwrap())?,
        usize::try_from(workers[2])?,
        usize::try_from(bursts[0]["hold"]["workers_held"].as_u64().unwrap())?,
    );

    let final_step = &second[0];
    let final_send_end = timestamp(&final_step["start"]) + step_length;
    let last_reply = exchanges.iter().max_by_key(|exchange| exchange.replied).unwrap();
    assert!(observed.delayed_reply && last_reply.received < final_send_end && last_reply.replied > final_send_end);
    assert!(timestamp(&final_step["end"]) >= last_reply.replied - TimeDelta::milliseconds(2));
    assert!(final_step["duration_seconds"].as_f64().unwrap() > final_step["send_window_seconds"].as_f64().unwrap());
    Ok(())
}
