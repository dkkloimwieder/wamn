//! Apply database changes to the same project and read each running instance.
mod common;

use std::{fs, path::Path, time::Duration};

use anyhow::{Context as _, Result, ensure};
use common::{
    App, Env,
    host::{FIXTURE, fixture},
    request,
};
use futures_util::future::join_all;
use k8s_openapi::{
    api::{batch::v1::Job, core::v1::Pod},
    jiff::Timestamp,
};
use kube::{
    Api, ResourceExt as _,
    api::{AttachParams, DeleteParams, DynamicObject, ListParams},
};
use serde_json::{Value, json};
use tokio::time::{Instant, interval, sleep, sleep_until, timeout, timeout_at};
use wamn_kubernetes::job::{ENV_OPERATION, OPERATION_ANNOTATION, WORKER_JOB_DEADLINE};

common::journey! {
    "requires: cluster, bin:helm, env:WAMN_RESULTS",
    async fn database_tuning() -> anyhow::Result<()> {
        let dir = Path::new(&std::env::var("WAMN_RESULTS")?).join("database-tuning");
        fs::create_dir_all(&dir)?;
        let mut app = App::prepare(&fixture(), FIXTURE).await?;
        let id = uuid::Uuid::now_v7().to_string();
        let created = app.routes.create(&id, &id, &id, "standard").await?;
        ensure!(created["value"]["id"] == id, "widget creation failed");

        let env = &app.env;
        let db = Database::new(env).await?;
        let baseline = db.read().await?;
        let path = dir.join("steps.json");
        let mut steps = vec![json!({"baseline":baseline})];
        fs::write(&path, serde_json::to_vec_pretty(&steps)?)?;
        let mut file: Value = serde_json::from_slice(&fs::read(&env.file)?)?;
        let database = &file["projects"][0]["database"];
        let memory: u64 = database["memory"].as_str().and_then(|s| s.strip_suffix("Mi"))
            .context("fixture memory in MiB")?.parse()?;
        // pg_settings uses 8 KiB blocks for buffers and cache, and KiB for work memory.
        ensure!(baseline[0]["started_ms"].is_number(), "cannot read the original database");
        let mut expected = baseline[0]["settings"].clone();
        expected["shared_buffers"]["setting"] = json!(((memory / 4).max(128) * 128).to_string());
        expected["effective_cache_size"]["setting"] = json!((memory * 3 / 4 * 128).to_string());
        expected["maintenance_work_mem"]["setting"] = json!(((memory / 16).max(64) * 1024).to_string());
        expected["io_method"]["setting"] = json!("worker");
        let mut failures = Vec::new();
        if let Err(error) = compare(&baseline, &expected, database) {
            steps[0]["failure"] = json!(error.to_string());
            failures.push("baseline".to_owned());
            fs::write(&path, serde_json::to_vec_pretty(&steps)?)?;
        }
        let defaults = expected;
        let mut expected = baseline[0]["settings"].clone();

        for (step, key, value) in [
            ("cpu", "cpu", 200),
            ("reload", "work_mem", 8),
            ("restart", "shared_buffers", 64),
            ("cache", "effective_cache_size", 160),
            ("remove_override", "work_mem", 0),
            ("replica", "instances", 2),
            ("restart_pair", "shared_buffers", 80),
            ("interrupt", "shared_buffers", 96),
            ("defaults", "parameters", 0),
        ] {
            let database = &mut file["projects"][0]["database"];
            match key {
                "cpu" => database[key] = json!(format!("{value}m")),
                "instances" => database[key] = json!(value),
                "work_mem" if value == 0 => {
                    database["parameters"].as_object_mut().context("parameters")?.remove(key);
                    expected[key].clone_from(&defaults[key]);
                }
                "parameters" => {
                    database.as_object_mut().context("database")?.remove(key);
                    expected.clone_from(&defaults);
                }
                _ => {
                    database["parameters"][key] = json!(format!("{value}MB"));
                    let units = if key == "work_mem" {1024} else {128};
                    expected[key]["setting"] = json!((value * units).to_string());
                }
            }
            fs::write(&env.file, serde_json::to_vec(&file)?)?;
            let database = &file["projects"][0]["database"];
            let mut observations = Observations::default();
            let mut retry_deadline = None;
            for attempt in 1.. {
                let interrupt = step == "interrupt" && attempt == 1;
                let mut record = json!({
                    "step":step, "attempt":attempt, "database":database, "changes":[],
                    "settings_ms":null, "exit_code":null
                });
                let result = db.apply(env, database, &expected, &mut observations, interrupt, &mut record).await;
                let succeeded = record["success"] == true;
                let end = result.unwrap_or_else(|error| {
                    record["failure"] = json!(diagnostic(&error.to_string()));
                    Instant::now()
                });
                let retry = step == "interrupt" && !succeeded;
                if record["failure"].is_null() {
                    if interrupt && (succeeded || !record["deleted_job"].is_string()) {
                        record["failure"] = json!("apply did not stop with the worker during restart");
                    } else if !retry && !succeeded {
                        record["failure"] = json!("apply failed");
                    }
                }
                if record["failure"].is_string() {
                    failures.push(format!("{step} attempt {attempt}"));
                }
                steps.push(record);
                fs::write(&path, serde_json::to_vec_pretty(&steps)?)?;
                if !retry { break; }
                if Instant::now() >= *retry_deadline.get_or_insert(end + WORKER_JOB_DEADLINE) {
                    failures.push(format!("{step} retry deadline"));
                    break;
                }
            }
        }

        if let Err(error) = read_widget(&mut app, &id).await {
            failures.push("row check".to_owned());
            steps.push(json!({"step":"row check","failure":diagnostic(&error.to_string())}));
            fs::write(&path, serde_json::to_vec_pretty(&steps)?)?;
        }
        ensure!(failures.is_empty(), "failed: {}", failures.join(", "));
        Ok(())
    }
}

async fn read_widget(app: &mut App, id: &str) -> Result<()> {
    // The original caller expires after 15 minutes.
    let env = &app.env;
    app.routes.bearer = request::caller(
        &env.org,
        &env.triple,
        &env.file,
        "reader",
        "Reader",
        common::DEFAULT_CALLER_SECONDS,
    )
    .await?
    .1;
    let (status, answer) =
        request::read(&app.routes, "/widget/list", &json!({"selector": {}})).await?;
    ensure!(
        status == 200
            && answer[0]["value"]["rows"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["id"] == id)),
        "widget missing after apply (HTTP {status}, error code {})",
        answer[0]["error"]["code"].as_str().unwrap_or("none")
    );
    Ok(())
}

fn now() -> i64 {
    Timestamp::now().as_millisecond()
}

const READ_LIMIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Observations {
    first: Option<Instant>,
    stable: Option<Instant>,
    starts: Vec<Option<i64>>,
}

struct Database {
    name: String,
    clusters: Api<DynamicObject>,
    pods: Api<Pod>,
    selector: ListParams,
}

impl Database {
    async fn new(env: &Env) -> Result<Self> {
        let client = &env.org.cluster.client;
        let ns = env.namespace();
        let clusters = common::postgres_clusters(client, &ns);
        let list = clusters.list_metadata(&ListParams::default()).await?;
        let [cluster] = list.items.as_slice() else {
            anyhow::bail!("expected one project Cluster")
        };
        let name = cluster.name_any();
        let selector = ListParams::default()
            .labels(&format!("cnpg.io/cluster={name},cnpg.io/podRole=instance"));
        Ok(Self {
            name,
            clusters,
            pods: Api::namespaced(client.clone(), &ns),
            selector,
        })
    }

    async fn read(&self) -> Result<Value> {
        let pods = timeout(READ_LIMIT, self.pods.list(&self.selector)).await??;
        let params = AttachParams::default().container("postgres");
        let reads = pods.iter().map(|pod| async {
            let name = pod.name_any();
            let output = timeout(READ_LIMIT, common::exec(
                &self.pods,
                &name,
                &params,
                [
                    "psql",
                    "-XAt",
                    "--set=ON_ERROR_STOP=1",
                    "--username=postgres",
                    "--dbname=postgres",
                    "--command",
                    "SELECT json_build_object('started_ms',floor(extract(epoch from pg_postmaster_start_time())*1000)::bigint,
                    'settings',json_object_agg(name,json_build_object('setting',setting,
                        'unit',unit,'pending_restart',pending_restart,'source',source)))
                 FROM pg_catalog.pg_settings WHERE name IN ('shared_buffers','effective_cache_size',
                    'maintenance_work_mem','io_method','work_mem','max_connections','max_wal_size',
                    'wal_keep_size','max_slot_wal_keep_size','wal_level')",
                ],
            ))
            .await;
            let mut reading = output
                .ok().and_then(Result::ok)
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .unwrap_or_else(|| json!({"error":"cannot read pg_settings"}));
            reading["pod"] = json!(name);
            reading["uid"] = json!(pod.metadata.uid);
            reading["ready"] = json!(pod.status.as_ref()
                .and_then(|status| status.conditions.as_ref())
                .and_then(|conditions| conditions.iter().find(|c| c.type_ == "Ready"))
                .map(|c| &c.status));
            reading
        });
        Ok(Value::Array(join_all(reads).await))
    }

    async fn cluster(&self) -> Value {
        let Ok(Ok(cluster)) = timeout(READ_LIMIT, self.clusters.get(&self.name)).await else {
            return json!({"error":"cannot read Cluster"});
        };
        let status = &cluster.data["status"];
        let ready = status["conditions"]
            .as_array()
            .and_then(|conditions| conditions.iter().find(|c| c["type"] == "Ready"));
        json!({
            "phase":status["phase"], "generation":cluster.metadata.generation,
            "ready":ready.map(|c| &c["status"]),
            "observedGeneration":ready.map(|c| &c["observedGeneration"]),
            "shared_buffers":cluster.data["spec"]["postgresql"]["parameters"]["shared_buffers"]
        })
    }

    async fn snapshot(&self) -> Value {
        let at = now();
        let (cluster, instances) = tokio::join!(self.cluster(), self.read());
        let instances = instances.unwrap_or_else(|_| json!({"error":"cannot list instance pods"}));
        json!({"at_ms":at, "cluster":cluster, "instances":instances})
    }

    async fn interrupt(&self, env: &Env, input: &Value, phase: &Value) -> Result<(String, Value)> {
        let mut restarting = false;
        loop {
            let state = self.cluster().await;
            if state["shared_buffers"] == input["parameters"]["shared_buffers"] {
                if state["ready"] == "False"
                    || (phase.is_string() && state["phase"].is_string() && state["phase"] != *phase)
                {
                    restarting = true;
                    if let Ok(worker) = stop_worker(env).await {
                        return Ok((worker, state));
                    }
                } else if restarting && state["ready"] == "True" {
                    anyhow::bail!("Cluster recovered before the worker stopped");
                }
            }
            sleep(Duration::from_millis(250)).await;
        }
    }

    async fn apply(
        &self,
        env: &Env,
        input: &Value,
        expected: &Value,
        observations: &mut Observations,
        interrupt: bool,
        record: &mut Value,
    ) -> Result<Instant> {
        let initial = if interrupt {
            self.cluster().await
        } else {
            Value::Null
        };
        let stop = self.interrupt(env, input, &initial["phase"]);
        let mut command = tokio::process::Command::from(env.org.command().await?);
        command
            .args(["env", "apply", "--env"])
            .arg(&env.file)
            .kill_on_drop(true);
        let mut poll = interval(Duration::from_secs(1));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut returned = None;
        let start = Instant::now();
        record["start_ms"] = json!(now());
        let first = *observations.first.get_or_insert(start);
        let apply = timeout_at(start + common::cluster::COMMAND_DEADLINE, command.output());
        tokio::pin!(apply, stop);
        loop {
            let retry = record["step"] == "interrupt" && record["success"] == false;
            let wait = if retry {
                Duration::from_secs(5)
            } else {
                Duration::from_mins(10)
            };
            let mut snapshot = tokio::select! {
                biased;
                result = &mut apply, if returned.is_none() => {
                    let end = Instant::now();
                    record["end_ms"] = json!(now());
                    record["apply_ms"] = json!((end - start).as_millis());
                    let mut snapshot = self.snapshot().await;
                    if let Some(pods) = snapshot["instances"].as_array()
                        && input["instances"] != pods.len()
                    {
                        snapshot["error"] = json!("unexpected number of database instances");
                    }
                    record["at_return"] = snapshot.clone();
                    match result {
                        Ok(Ok(output)) => {
                            record["exit_code"] = json!(output.status.code());
                            record["success"] = json!(output.status.success());
                            if !output.status.success() {
                                let error = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
                                record["error"] = json!(diagnostic(&error));
                            }
                        }
                        Ok(Err(error)) => {
                            record["success"] = json!(false);
                            record["error"] = json!(diagnostic(&error.to_string()));
                        }
                        Err(_) => {
                            record["success"] = json!(false);
                            record["error"] = json!("apply timed out");
                        }
                    }
                    returned = Some(end);
                    snapshot
                }
                () = sleep_until(returned.unwrap_or(start) + wait), if returned.is_some() => {
                    if retry {
                        return returned.context("apply return");
                    }
                    anyhow::bail!("database settings did not settle");
                }
                result = &mut stop, if interrupt && returned.is_none() && record["deleted_job"].is_null() && record["failure"].is_null() => {
                    match result {
                        Ok((worker, state)) => {
                            record["deleted_job"] = json!(worker);
                            record["deleted_ms"] = json!(now());
                            record["changes"].as_array_mut().context("changes")?
                                .push(json!({"at_ms":now(), "cluster":state}));
                        }
                        Err(error) => record["failure"] = json!(error.to_string()),
                    }
                    continue;
                }
                state = async { poll.tick().await; self.snapshot().await } => state,
            };
            let observed = Instant::now();
            let instances = &snapshot["instances"];
            let changes = record["changes"].as_array_mut().context("changes")?;
            // A fast restart can happen entirely between two successful reads.
            let starts = instances
                .as_array()
                .into_iter()
                .flatten()
                .map(|pod| pod["started_ms"].as_i64());
            if !starts.clone().eq(observations.starts.iter().copied()) {
                observations.stable = None;
                observations.starts.clear();
                observations.starts.extend(starts);
            }
            if changes.last().is_none_or(|last| {
                last["instances"] != *instances || last["cluster"] != snapshot["cluster"]
            }) {
                changes.push(snapshot.clone());
            }
            if compare(instances, expected, input).is_err() {
                observations.stable = None;
                continue;
            }
            let since = *observations.stable.get_or_insert(observed);
            let Some(end) = returned else { continue };
            if observed - since.max(end) < Duration::from_secs(30) {
                continue;
            }
            let end_ms = record["end_ms"].as_i64().context("apply end")?;
            let mut instances = snapshot["instances"].take();
            for instance in instances.as_array_mut().context("instances")? {
                instance["restart_after_return"] = json!(
                    instance["started_ms"]
                        .as_i64()
                        .context("postmaster start")?
                        > end_ms
                );
            }
            record["settings_ms"] = json!(since.saturating_duration_since(start).as_millis());
            if record["step"] == "interrupt" {
                record["settings_from_first_ms"] = json!((since - first).as_millis());
            }
            record["instances"] = instances;
            return Ok(end);
        }
    }
}

async fn stop_worker(env: &Env) -> Result<String> {
    let jobs = Api::<Job>::namespaced(env.org.cluster.client.clone(), &env.namespace());
    let list = jobs.list(&ListParams::default()).await?;
    let mut workers = list.iter().filter(|job| {
        job.annotations()
            .get(OPERATION_ANNOTATION)
            .is_some_and(|op| op == ENV_OPERATION)
            && job.status.as_ref().and_then(|s| s.active) == Some(1)
    });
    let worker = workers.next().context("active apply Job")?.name_any();
    ensure!(workers.next().is_none(), "multiple active workers");
    jobs.delete(&worker, &DeleteParams::foreground()).await?;
    Ok(worker)
}

fn diagnostic(error: &str) -> String {
    error
        .lines()
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            if [
                "://",
                "password",
                "token",
                "secret",
                "bearer",
                "credential",
                "wamn_pat_",
                "eyj",
                "-----",
                "host=",
                "dbname=",
            ]
            .iter()
            .any(|s| lower.contains(s))
                || line
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|s| s.len() >= 40)
            {
                "[redacted]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn compare(instances: &Value, expected: &Value, input: &Value) -> Result<()> {
    let readings = instances.as_array().context("instance readings")?;
    ensure!(
        input["instances"] == readings.len(),
        "missing database instance"
    );
    for instance in readings {
        ensure!(instance["started_ms"].is_number(), "unavailable instance");
        for (name, wanted) in expected.as_object().context("baseline settings")? {
            let actual = &instance["settings"][name];
            ensure!(
                actual["setting"] == wanted["setting"]
                    && actual["unit"] == wanted["unit"]
                    && actual["pending_restart"] == false,
                "{}: {name} differs or needs restart",
                instance["pod"]
            );
        }
    }
    Ok(())
}
