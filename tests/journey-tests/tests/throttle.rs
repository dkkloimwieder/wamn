//! Exercise request admission while the project reader is stopped and while sampling fails.
mod common;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use async_nats::jetstream::consumer::pull;
use common::{App, Env, Observed, Routes, host, inject_project_fault, request, scale_deployment};
use futures_util::{StreamExt as _, future::try_join_all};
use k8s_openapi::api::{apps::v1::Deployment, core::v1::Pod};
use kube::{
    Api,
    api::{ListParams, Patch, PatchParams},
    core::Selector,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use wamn_event::{CdcIdentity, Op, SourceEvent};
use wamn_registry::name;

const WAIT: Duration = Duration::from_mins(5);
// crates/plugin/src/capture.rs: Settings::default() interval (1 s) plus SAMPLE_TIMEOUT (2 s).
const SAMPLE_WAIT: Duration = Duration::from_secs(3);
const MIB: i64 = 1024 * 1024;
// PostgreSQL 19 keeps the larger of the two segment counts after the restart
// segment. With both at 64 MiB, safe_wal_size starts at 64–80 MiB for 16 MiB
// segments. The host reads max_slot_wal_keep_size and uses 1 - safe / 64 MiB.
// Refusals start at 32 MiB safe and reach 100% at 16 MiB, leaving a full
// segment for outstanding writes before PostgreSQL can report unreserved.
const LIMIT: i64 = 64 * MIB;

common::journey! {
    async fn capture_throttles_request_writes() -> anyhow::Result<()> {
        let app = App::prepare(&host::fixture(), host::FIXTURE).await?;
        let env = &app.env;
        let client = &env.org.cluster.client;
        let ns = env.namespace();
        let triple = &env.triple;
        let database = common::active_project_database(&env.org.cluster, triple).await?;
        let (_, instance) = name::project_database_identity(&database).context("project instance")?;
        let reader = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
        let spec = Api::<Deployment>::namespaced(client.clone(), &ns).get(&reader).await?
            .spec.context("reader deployment")?;
        ensure!(spec.replicas == Some(1));
        let mut monitor = Monitor {
            db: env.observe().await?,
            capture: name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance),
            pods: Api::namespaced(client.clone(), &ns),
            selector: ListParams::default().labels_from(&Selector::try_from(spec.selector)?),
            readers: HashSet::new(),
            report: Report::default(),
        };

        // Apply after the last deploy so Helm cannot restore the project defaults.
        let clusters = common::postgres_clusters(client, &ns);
        let cluster = name::project_cluster(&database);
        let original = clusters.get(&cluster).await?;
        let parameters = &original.data["spec"]["postgresql"]["parameters"];
        let retention = async |allowance: Value, keep: Value| {
            let patch = json!({"spec":{"postgresql":{"parameters":{
                "max_slot_wal_keep_size": allowance, "wal_keep_size": keep
            }}}});
            clusters.patch(&cluster, &PatchParams::default(), &Patch::Merge(patch)).await
        };
        let limit = json!(format!("{}MB", LIMIT / MIB));
        let result = async {
            retention(limit.clone(), limit).await?;
            monitor.exercise(env, &app.routes, &reader).await
        }
        .await;
        let restore = retention(parameters["max_slot_wal_keep_size"].clone(), parameters["wal_keep_size"].clone()).await;
        monitor.report.save()?;
        restore?;
        result
    }
}

#[derive(Default, Serialize)]
struct Requests {
    sent: u32,
    refused: u32,
    refused_share: Option<f64>,
}

#[derive(Default, Serialize)]
struct Report {
    peak_retained_bytes: i64,
    minimum_safe_bytes: Option<i64>,
    allowance_bytes: i64,
    wal_keep_bytes: i64,
    reader_restarts: i32,
    unexpected_replacements: usize,
    catch_up_events_per_second: Option<f64>,
    steady_events_per_second: Option<f64>,
    total: Requests,
    // Each group uses its pre-send phase. The host samples once per second, so only
    // groups sent after we observe the crossing count toward full refusal.
    below: Requests,
    between: Requests,
    above: Requests,
    stale: Requests,
}

impl Report {
    fn save(&mut self) -> anyhow::Result<()> {
        let phases = [
            &mut self.below,
            &mut self.between,
            &mut self.above,
            &mut self.stale,
        ];
        self.total.sent = phases.iter().map(|phase| phase.sent).sum();
        self.total.refused = phases.iter().map(|phase| phase.refused).sum();
        for phase in phases.into_iter().chain([&mut self.total]) {
            phase.refused_share =
                (phase.sent > 0).then(|| f64::from(phase.refused) / f64::from(phase.sent));
        }
        let report = serde_json::to_string(self)?;
        println!("{report}");
        if let Some(dir) = std::env::var_os("WAMN_RESULTS").filter(|s| !s.is_empty()) {
            std::fs::write(std::path::Path::new(&dir).join("throttle.json"), report)?;
        }
        Ok(())
    }
}

struct Monitor {
    db: Observed,
    capture: String,
    pods: Api<Pod>,
    selector: ListParams,
    readers: HashSet<String>,
    report: Report,
}

impl Monitor {
    async fn sample(&mut self) -> anyhow::Result<(i64, i64)> {
        let (usable, safe, retained, confirmed, allowance, keep): (bool, i64, i64, i64, i64, i64) =
            sqlx::query_as("SELECT wal_status IN ('reserved','extended') AND invalidation_reason IS NULL,
                safe_wal_size, (pg_current_wal_lsn()-restart_lsn)::bigint,
                (confirmed_flush_lsn-'0/0'::pg_lsn)::bigint,
                (SELECT setting::bigint FROM pg_settings WHERE name='max_slot_wal_keep_size' AND unit='MB'),
                (SELECT setting::bigint FROM pg_settings WHERE name='wal_keep_size' AND unit='MB')
                FROM pg_replication_slots WHERE database=current_database() AND slot_name=$1")
                .bind(&self.capture).fetch_one(&mut self.db.connection).await?;
        let r = &mut self.report;
        r.allowance_bytes = allowance * MIB;
        r.wal_keep_bytes = keep * MIB;
        ensure!(usable && safe > 0, "reader position at risk");
        ensure!(
            r.allowance_bytes == LIMIT && r.wal_keep_bytes == LIMIT,
            "project retention changed"
        );
        r.peak_retained_bytes = r.peak_retained_bytes.max(retained);
        r.minimum_safe_bytes = Some(r.minimum_safe_bytes.map_or(safe, |old| old.min(safe)));
        for pod in self.pods.list(&self.selector).await?.items {
            self.readers.insert(pod.metadata.uid.context("reader UID")?);
            // Only the deliberate scale to zero and back accounts for a second UID.
            r.unexpected_replacements = self.readers.len().saturating_sub(2);
            if let Some(container) = pod
                .status
                .and_then(|s| s.container_statuses)
                .into_iter()
                .flatten()
                .find(|c| c.name == "reader")
            {
                r.reader_restarts = r.reader_restarts.max(container.restart_count);
            }
        }
        ensure!(
            r.reader_restarts == 0 && r.unexpected_replacements == 0,
            "reader restarted or changed"
        );
        Ok((safe, confirmed))
    }

    async fn during<T>(
        &mut self,
        action: impl Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        tokio::pin!(action);
        loop {
            tokio::select! {
                result = &mut action => return result,
                () = sleep(Duration::from_millis(500)) => { self.sample().await?; }
            }
        }
    }

    async fn exercise(&mut self, env: &Env, routes: &Routes, reader: &str) -> anyhow::Result<()> {
        request::until(WAIT, "project retention reload", async || {
            let limits: (i64, i64) = sqlx::query_as(
                "SELECT pg_size_bytes(current_setting('max_slot_wal_keep_size')),
                pg_size_bytes(current_setting('wal_keep_size'))",
            )
            .fetch_one(&mut self.db.connection)
            .await?;
            Ok((limits == (LIMIT, LIMIT)).then_some(()))
        })
        .await?;
        ensure!(self.sample().await?.0 > LIMIT / 2 && self.readers.len() == 1);
        let ns = env.namespace();
        let scale = |n| scale_deployment(&env.org.cluster.client, &ns, reader, n, WAIT);
        let pressure = async {
            self.during(scale(0)).await?;
            let accepted = timeout(WAIT, self.pressure(routes))
                .await
                .context("reach full refusal")??;
            let stream = self.during(common::nats::capture_messages(env)).await?;
            anyhow::Ok((accepted, stream))
        }
        .await;
        if pressure.is_err() {
            scale(1).await?;
        } else {
            self.during(scale(1)).await?;
        }
        let (accepted, (_forward, mut stream)) = pressure?;
        let mut events = HashMap::new();
        self.report.catch_up_events_per_second =
            Some(self.drain(&mut stream, &accepted, &mut events).await?);
        request::until(WAIT, "reader restores headroom", async || {
            Ok((self.sample().await?.0 > LIMIT / 2).then_some(()))
        })
        .await?;
        ensure!(self.readers.len() == 2);
        sleep(SAMPLE_WAIT).await;
        let mut steady = Vec::new();
        for _ in 0..10 {
            ensure!(self.sample().await?.0 > LIMIT / 2);
            writes(routes, &mut self.report.below, &mut steady).await?;
            sleep(Duration::from_millis(100)).await;
        }
        ensure!(self.report.below.refused == 0, "writes did not resume");

        self.report.steady_events_per_second =
            Some(self.drain(&mut stream, &steady, &mut events).await?);
        steady.clear();

        // Only the sampler needs this conversion. The observer uses pg_settings.
        let fault = async {
            inject_project_fault(
                env,
                "REVOKE EXECUTE ON FUNCTION pg_catalog.pg_size_bytes(text) FROM PUBLIC",
            )
            .await?;
            self.during(async {
                sleep(Duration::from_secs(5)).await;
                read(routes).await
            })
            .await?;
            for _ in 0..4 {
                ensure!(self.sample().await?.0 > LIMIT / 2);
                writes(routes, &mut self.report.stale, &mut steady).await?;
            }
            ensure!(
                self.report.stale.sent == self.report.stale.refused,
                "stale sample admitted writes"
            );
            anyhow::Ok(())
        }
        .await;
        inject_project_fault(
            env,
            "GRANT EXECUTE ON FUNCTION pg_catalog.pg_size_bytes(text) TO PUBLIC",
        )
        .await?;
        fault?;
        sleep(SAMPLE_WAIT).await;
        ensure!(self.sample().await?.0 > LIMIT / 2);
        writes(routes, &mut self.report.below, &mut steady).await?;
        ensure!(self.report.below.refused == 0, "sampler did not recover");
        self.drain(&mut stream, &steady, &mut events).await?;
        Ok(())
    }

    async fn pressure(&mut self, routes: &Routes) -> anyhow::Result<Vec<String>> {
        let mut accepted = Vec::new();
        loop {
            let safe = self.sample().await?.0;
            ensure!(self.readers.len() == 1, "reader replaced while stopped");
            if safe <= LIMIT / 4 {
                break;
            }
            let phase = if safe >= LIMIT / 2 {
                &mut self.report.below
            } else {
                &mut self.report.between
            };
            // Only four concurrent requests. Finish them before sampling the next group.
            writes(routes, phase, &mut accepted).await?;
            sleep(Duration::from_millis(100)).await;
        }
        let middle = &self.report.between;
        ensure!(self.report.below.sent > 0 && self.report.below.refused == 0);
        ensure!(
            middle.refused > 0 && middle.refused < middle.sent,
            "expected partial refusal"
        );
        self.during(async {
            sleep(SAMPLE_WAIT).await;
            read(routes).await
        })
        .await?;
        for _ in 0..5 {
            ensure!(self.sample().await?.0 <= LIMIT / 4);
            writes(routes, &mut self.report.above, &mut accepted).await?;
        }
        ensure!(
            self.report.above.sent == self.report.above.refused,
            "full refusal failed"
        );
        Ok(accepted)
    }

    async fn drain(
        &mut self,
        stream: &mut pull::Stream,
        accepted: &[String],
        events: &mut HashMap<CdcIdentity, u32>,
    ) -> anyhow::Result<f64> {
        // Each successful request finishes its write log in the counter insert transaction.
        let token = common::fixture_operation_tokens(&host::fixture())?("counter.create")?;
        let transactions: Vec<i64> = sqlx::query_scalar(
            "SELECT xmin::text::bigint FROM platform.write_log
            WHERE operation=$1 AND idempotency_key=ANY($2) AND result IS NOT NULL",
        )
        .bind(wamn_package::sealed_operation_reference(token.as_str()))
        .bind(accepted)
        .fetch_all(&mut self.db.connection)
        .await?;
        let mut pending: HashSet<_> = transactions
            .into_iter()
            .map(u32::try_from)
            .collect::<Result<_, _>>()?;
        ensure!(
            pending.len() == accepted.len(),
            "missing successful write transaction"
        );
        let mut last_commit = 0;
        let mut first = None;
        let mut last = None;
        timeout(
            WAIT,
            self.during(async {
                while !pending.is_empty() {
                    let msg = stream.next().await.context("project stream ended")??;
                    let SourceEvent::Cdc(event) = SourceEvent::decode(&msg.payload)
                        .map_err(|_| anyhow::anyhow!("invalid capture event"))?;
                    if event.table != "counter" || event.op != Op::Insert {
                        continue;
                    }
                    if let Some(previous) = events.insert(event.identity, event.txid) {
                        ensure!(previous == event.txid, "event position changed transaction");
                        continue;
                    }
                    ensure!(
                        pending.remove(&event.txid),
                        "unexpected counter transaction"
                    );
                    last_commit = last_commit.max(event.identity.commit_lsn);
                    let at = msg.info().map_err(anyhow::Error::from_boxed)?.published;
                    first.get_or_insert(at);
                    last = Some(at);
                }
                anyhow::Ok(())
            }),
        )
        .await
        .context("match all accepted writes to published events")??;
        request::until(WAIT, "PostgreSQL confirms the final commit", async || {
            Ok((u64::try_from(self.sample().await?.1)? > last_commit).then_some(()))
        })
        .await?;
        let seconds = (last.context("last publication")? - first.context("first publication")?)
            .as_seconds_f64();
        ensure!(seconds > 0.0);
        Ok(f64::from(u32::try_from(accepted.len() - 1)?) / seconds)
    }
}

async fn read(routes: &Routes) -> anyhow::Result<()> {
    let (status, body) = request::read(routes, "/widget/list", &json!({"selector":{}})).await?;
    ensure!(
        status == 200 && body[0]["value"]["rows"].is_array(),
        "read failed during refusal"
    );
    Ok(())
}

async fn writes(
    routes: &Routes,
    counts: &mut Requests,
    accepted: &mut Vec<String>,
) -> anyhow::Result<()> {
    // Random text resists TOAST compression. Each request carries a single 32 KiB label.
    let mut label = String::with_capacity(32 * 1024);
    for _ in 0..1024 {
        label.push_str(
            Uuid::new_v4()
                .simple()
                .encode_lower(&mut Uuid::encode_buffer()),
        );
    }
    let responses = try_join_all((0..4).map(|_| async {
        let key = Uuid::new_v4().to_string();
        let response = routes
            .client
            .post(format!("{}/counter/create", routes.endpoint))
            .header("Host", &routes.host)
            .bearer_auth(&routes.bearer)
            .json(&json!([{"request_id":key,"idempotency_key":key,"label":label}]))
            .send()
            .await?;
        let status = response.status().as_u16();
        let body: Value = serde_json::from_slice(&common::response_body(response).await?)?;
        match status {
            200 if body[0]["request_id"] == key && body[0]["value"].is_object() => Ok(Some(key)),
            503 if body["error"]["code"] == "retry" => Ok(None),
            _ => anyhow::bail!("unexpected write response (HTTP {status})"),
        }
    }))
    .await?;
    counts.sent += u32::try_from(responses.len())?;
    for key in responses {
        if let Some(key) = key {
            accepted.push(key);
        } else {
            counts.refused += 1;
        }
    }
    Ok(())
}
