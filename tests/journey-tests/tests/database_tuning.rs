//! Apply database changes to the same project and read each running instance.
mod common;

use std::{fs, path::Path, time::Duration};

use anyhow::{Context as _, Result, ensure};
use common::{
    App, Env,
    host::{FIXTURE, fixture, reapply},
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
use tokio::time::{Instant, interval, sleep};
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
        let mut database = file["projects"][0]["database"].take();
        let memory: u64 = database["memory"].as_str().and_then(|s| s.strip_suffix("Mi"))
            .context("fixture memory in MiB")?.parse()?;
        // pg_settings uses 8 KiB blocks for buffers and cache, and KiB for work memory.
        ensure!(baseline[0]["started_ms"].is_number(), "cannot read the original database");
        let mut expected = baseline[0]["settings"].clone();
        expected["shared_buffers"]["setting"] = json!(((memory / 4).max(128) * 128).to_string());
        expected["effective_cache_size"]["setting"] = json!(((memory * 3 / 4).max(4096) * 128).to_string());
        expected["maintenance_work_mem"]["setting"] = json!(((memory / 16).max(64) * 1024).to_string());
        expected["io_method"]["setting"] = json!("worker");
        let mut failures = Vec::new();
        if let Err(error) = compare(&baseline, &expected) {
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
            ("cache", "effective_cache_size", 192),
            ("replica", "instances", 2),
            ("restart_pair", "shared_buffers", 80),
            ("interrupt", "shared_buffers", 96),
            ("defaults", "parameters", 0),
        ] {
            match key {
                "cpu" => database[key] = json!(format!("{value}m")),
                "instances" => database[key] = json!(value),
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
            let mut deadline = None;
            for attempt in 0.. {
                let interrupt = step == "interrupt" && attempt == 0;
                if attempt == 1 {
                    deadline = Some(Instant::now() + WORKER_JOB_DEADLINE);
                }
                let mut record = json!({
                    "step":step, "attempt":attempt+1, "database":database, "changes":[], "poll_errors":[]
                });
                let result = db.apply(env, &database, interrupt, deadline, &mut record).await;
                let succeeded = record["success"] == true;
                let outcome = result.and_then(|()| {
                    if interrupt {
                        ensure!(!succeeded && record["deleted_job"].is_string(), "apply did not stop with the worker");
                    } else if succeeded {
                        validate(&record, &expected, &database)?;
                    } else {
                        anyhow::bail!("apply failed");
                    }
                    Ok(())
                });
                let retry = deadline.filter(|end| !succeeded && Instant::now() < *end);
                if let Err(error) = &outcome {
                    record["failure"] = json!(diagnostic(&error.to_string()));
                    if retry.is_none() {
                        failures.push(format!("{step} attempt {}", attempt+1));
                    }
                }
                steps.push(record);
                fs::write(&path, serde_json::to_vec_pretty(&steps)?)?;
                if succeeded { break; }
                if interrupt { continue; }
                let Some(end) = retry else { break };
                if tokio::time::timeout_at(end, sleep(Duration::from_secs(5))).await.is_err() {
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
    app.routes.bearer = request::caller(&env.org, &env.triple, &env.file, "reader", "Reader")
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
        let pods = self.pods.list(&self.selector).await?;
        let params = AttachParams::default().container("postgres");
        let reads = pods.iter().map(|pod| async {
            let name = pod.name_any();
            let output = common::exec(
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
            )
            .await;
            let mut reading = output
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .unwrap_or_else(|| json!({"error":"cannot read pg_settings"}));
            reading["pod"] = json!(name);
            reading
        });
        Ok(Value::Array(join_all(reads).await))
    }

    async fn sample(&self, record: &mut Value) -> Result<bool> {
        let (cluster, pods) = tokio::try_join!(
            self.clusters.get(&self.name),
            self.pods.list(&self.selector)
        )?;
        let status = &cluster.data["status"];
        let ready = status["conditions"]
            .as_array()
            .and_then(|conditions| conditions.iter().find(|c| c["type"] == "Ready"));
        let mut instances = json!({});
        for pod in pods {
            let status = pod.status.as_ref();
            instances[pod.name_any()] = json!({
                "node":pod.spec.as_ref().and_then(|s| s.node_name.as_ref()),
                "start":status.and_then(|s| s.start_time.as_ref()),
                "deleting":pod.metadata.deletion_timestamp,
                "containers":status.and_then(|s| s.container_statuses.as_ref()).and_then(|cs|
                    cs.iter().find(|c| c.name=="postgres")).map(|c| (c.ready,c.restart_count))
            });
        }
        let state = json!({"phase":status["phase"],"generation":cluster.metadata.generation,
            "ready":ready.map(|c| &c["status"]), "observedGeneration":ready.map(|c| &c["observedGeneration"]),
            "pods":instances,"shared_buffers":cluster.data["spec"]["postgresql"]["parameters"]["shared_buffers"]});
        let changes = record["changes"].as_array_mut().context("changes")?;
        if changes.last().is_some_and(|last| last["state"] == state) {
            return Ok(false);
        }
        changes.push(json!({"at_ms":now(),"state":state}));
        Ok(true)
    }

    async fn apply(
        &self,
        env: &Env,
        input: &Value,
        interrupt: bool,
        deadline: Option<Instant>,
        record: &mut Value,
    ) -> Result<()> {
        self.sample(record).await?;
        let mut poll = interval(Duration::from_millis(250));
        let start = Instant::now();
        record["start_ms"] = json!(now());
        let command = async {
            let apply = reapply(env, |file| file["projects"][0]["database"] = input.clone());
            if let Some(end) = deadline {
                tokio::time::timeout_at(end, apply).await?
            } else {
                apply.await
            }
        };
        tokio::pin!(command);
        let result = loop {
            tokio::select! {
                result = &mut command => break result,
                _ = poll.tick() => {
                    if let Err(error) = self.poll(env, input, interrupt, record).await {
                        record["poll_errors"].as_array_mut().context("poll errors")?
                            .push(json!({"at_ms":now(),"error":diagnostic(&error.to_string())}));
                    }
                }
            }
        };
        let end = Instant::now();
        record["end_ms"] = json!(now());
        record["duration_ms"] = json!(end.duration_since(start).as_millis());
        record["success"] = json!(result.is_ok());
        if let Err(error) = result {
            record["error"] = json!(diagnostic(&error.to_string()));
            return Ok(());
        }
        record["instances"] = self.read().await?;
        let mut stable = end;
        while stable.elapsed() < Duration::from_secs(30) {
            ensure!(
                end.elapsed() < WORKER_JOB_DEADLINE,
                "database never settled"
            );
            poll.tick().await;
            if self.sample(record).await? {
                stable = Instant::now();
            }
        }
        record["settled_ms"] = json!(end.elapsed().as_millis());
        record["after"] = self.read().await?;
        Ok(())
    }

    async fn poll(
        &self,
        env: &Env,
        input: &Value,
        interrupt: bool,
        record: &mut Value,
    ) -> Result<()> {
        self.sample(record).await?;
        if interrupt && record["deleted_job"].is_null() {
            let changes = record["changes"].as_array().context("changes")?;
            let state = &changes.last().context("Cluster state")?["state"];
            if state["shared_buffers"] == input["parameters"]["shared_buffers"]
                && (state["phase"] != changes[0]["state"]["phase"]
                    || state["ready"] == "False"
                    || state["pods"] != changes[0]["state"]["pods"])
            {
                record["deleted_job"] = json!(stop_worker(env).await?);
                record["deleted_ms"] = json!(now());
            }
        }
        Ok(())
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

fn compare(instances: &Value, expected: &Value) -> Result<()> {
    for instance in instances.as_array().context("instance readings")? {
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

fn validate(record: &Value, expected: &Value, input: &Value) -> Result<()> {
    let instances = record["instances"].as_array().context("instances")?;
    ensure!(
        input["instances"] == instances.len(),
        "missing database instance"
    );
    compare(&record["instances"], expected)?;
    let end = record["end_ms"].as_i64().context("apply end")?;
    let after = record["after"].as_array().context("settled instances")?;
    ensure!(
        after.len() == instances.len()
            && instances.iter().all(|first| {
                first["started_ms"]
                    .as_i64()
                    .is_some_and(|start| start <= end)
                    && after.iter().any(|last| {
                        last["pod"] == first["pod"] && last["started_ms"] == first["started_ms"]
                    })
            }),
        "PostgreSQL restarted or became unavailable after apply"
    );
    Ok(())
}
