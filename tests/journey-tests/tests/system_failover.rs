//! Run alone on a replicated system database.

mod common;

use anyhow::{Context as _, Result, ensure};
use common::cluster_support::{SYSTEM_CLUSTER, system_primary_pod};
use common::{Org, PLATFORM, cluster::COMMAND_DEADLINE, host, request::until};
use futures_util::StreamExt as _;
use hyper::StatusCode;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{DeleteParams, ListParams};
use kube::{Api, ResourceExt as _};
use secrecy::ExposeSecret as _;
use serde::Serialize;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::{collections::BTreeMap, rc::Rc, time::Duration};
use tokio::time::{Instant, sleep, timeout};
use wamn_identity_protocol::wire::{PASSWORD_RENEW_PATH, PASSWORD_SESSION_PATH, SessionResponse};
use wamn_registry::name;

const SIGN_IN: Duration = Duration::from_secs(4);
const WRITE: Duration = Duration::from_secs(1);
const LIMIT: Duration = Duration::from_secs(10);

#[derive(Serialize)]
struct Attempt {
    start_ms: u128,
    end_ms: u128,
    result: String,
    unknown: bool,
}

type Stage = Cell<&'static str>;

async fn attempt<T>(
    start: Instant,
    request: impl AsyncFnOnce(&Stage) -> Result<(StatusCode, Option<T>)>,
) -> (Attempt, Option<T>) {
    let start_ms = start.elapsed().as_millis();
    let stage = Stage::new("web transport");
    let (result, value, unknown) = match timeout(LIMIT, request(&stage)).await {
        Err(_) => (format!("{} timeout", stage.get()), None, true),
        Ok(Err(_)) => (stage.get().to_owned(), None, true),
        Ok(Ok((_, Some(value)))) => ("ok".into(), Some(value), false),
        Ok(Ok((status, None))) => (status.as_u16().to_string(), None, status.is_server_error()),
    };
    let end_ms = start.elapsed().as_millis();
    let entry = Attempt {
        start_ms,
        end_ms,
        result,
        unknown,
    };
    (entry, value)
}

#[derive(Default)]
struct Progress {
    successes: Cell<usize>,
    pending: Cell<usize>,
}

async fn traffic<T>(
    start: Instant,
    interval: Duration,
    progress: &Progress,
    pause: &Cell<bool>,
    promoted: &Cell<Option<u128>>,
    (log, saved): (&mut Vec<Attempt>, &mut Vec<T>),
    request: impl AsyncFn(usize, &Stage) -> Result<(StatusCode, Option<T>)>,
) {
    let mut ticks = tokio::time::interval_at(start, interval);
    let run = async |index: usize| {
        attempt(start, async |stage: &Stage| request(index, stage).await).await
    };
    let mut pending = futures_util::stream::FuturesUnordered::new();
    loop {
        tokio::select! {
            _ = ticks.tick() => {
                if !pause.get() {
                    pending.push(run(log.len() + pending.len()));
                }
            }
            Some((entry, value)) = pending.next() => {
                if let Some(value) = value { saved.push(value); }
                let pos = log.partition_point(|a| a.start_ms < entry.start_ms);
                log.insert(pos, entry);
                progress.successes.set(match promoted.get() {
                    None => saved.len(),
                    Some(at) => log.iter().rev().take_while(|a| a.start_ms > at && a.result == "ok").count(),
                });
            }
        }
        progress.pending.set(pending.len());
    }
}

fn metrics(log: &[Attempt], interval: Duration) -> Value {
    let mut failures = BTreeMap::<_, usize>::new();
    let mut ends = Vec::new();
    let mut slowest = 0;
    for a in log {
        if a.result == "ok" {
            ends.push(a.end_ms);
            slowest = slowest.max(a.end_ms - a.start_ms);
        } else {
            *failures.entry(&a.result).or_default() += 1;
        }
    }
    ends.sort_unstable();
    let longest = ends.windows(2).map(|p| p[1] - p[0]).max().unwrap_or(0);
    let mut failed = log.iter().enumerate().filter(|(_, a)| a.result != "ok");
    let outage = failed.next().map_or(Some(0), |(i, first)| {
        let last = failed.next_back().map_or(i, |(j, _)| j);
        log.get(last + 1).map(|next| next.start_ms - first.start_ms)
    });
    json!({"outage_ms":outage,"longest_success_gap_ms":longest,"slowest_success_ms":slowest,
        "interval_ms":interval.as_millis(),"attempts":log.len(),"failed":log.len()-ends.len(),
        "unknown":log.iter().filter(|a| a.unknown).count(),"classes":failures})
}

async fn ready_instances(
    db: &kube::core::DynamicObject,
    pods: &Api<Pod>,
    instances: u64,
    deleted: &str,
) -> Result<bool> {
    let generation = db.metadata.generation.context("Cluster generation")?;
    let status = &db.data["status"];
    let current = status["conditions"].as_array().is_some_and(|cs| {
        cs.iter().any(|c| {
            c["type"] == "Ready" && c["status"] == "True" && c["observedGeneration"] == generation
        })
    });
    if !current || status["readyInstances"] != instances {
        return Ok(false);
    }
    let selector = format!("cnpg.io/cluster={SYSTEM_CLUSTER},cnpg.io/podRole=instance");
    let members = pods.list(&ListParams::default().labels(&selector)).await?;
    let replaced = |p: &Pod| p.metadata.uid.as_deref().is_some_and(|uid| uid != deleted);
    Ok(u64::try_from(members.items.len())? == instances
        && members.items.iter().all(|p| host::ready(p) && replaced(p)))
}

async fn restarts(org: &Org) -> Result<Value> {
    let client = &org.cluster.client;
    let list = async |ns: &str, selector: &str| {
        Api::<Pod>::namespaced(client.clone(), ns)
            .list(&ListParams::default().labels(selector))
            .await
    };
    let resource = name::control_resource(&org.name);
    let control = format!("app.kubernetes.io/name={resource}");
    let mut result = json!({});
    for (group, pods) in [
        ("identity", common::identity_pods(client).await?.1),
        ("control", list(org.name.as_str(), &control).await?.items),
        ("poolers", list(PLATFORM, "cnpg.io/poolerName").await?.items),
    ] {
        ensure!(!pods.is_empty(), "missing {group} pods");
        for pod in pods {
            let key = pod.name_any();
            result[group][&key]["uid"] = json!(pod.metadata.uid);
            let containers = pod.status.and_then(|s| s.container_statuses);
            for c in containers.context("container status")? {
                result[group][&key][&c.name] = json!(c.restart_count);
            }
        }
    }
    Ok(result)
}

common::journey! {
    async fn system_failover() -> anyhow::Result<()> {
        let client = &common::load_cluster().await?.client;
        let clusters = common::postgres_clusters(client, PLATFORM);
        let system = clusters.get(SYSTEM_CLUSTER).await?;
        let instances = system.data["spec"]["instances"].as_u64().unwrap_or_default();
        let status = &system.data["status"];
        ensure!(instances >= 3 && status["readyInstances"].as_u64().unwrap_or_default() >= 3,
            "run cargo xtask journey-cluster --system-database-instances 3 and wait for three ready instances");
        let old = status["currentPrimary"].as_str().context("system primary")?;
        let pods = Api::<Pod>::namespaced(client.clone(), PLATFORM);
        let (ref org, owner, password) = Org::create_with_password().await
            .map_err(|_| anyhow::anyhow!("create org and owner session"))?;
        let email = format!("member-{}@example.com", org.name);
        let (id, token, member_password) = host::member_with_password(org, &email).await
            .map_err(|_| anyhow::anyhow!("create member"))?;
        let mut users = vec![(owner, password), (email, member_password)];
        for i in 2..4 {
            let email = format!("member{i}-{}@example.com", org.name);
            let (_, _, password) = host::member_with_password(org, &email).await
                .map_err(|_| anyhow::anyhow!("create sign-in user"))?;
            users.push((email, password));
        }
        let role = || json!({"principal_id":id.to_string()});
        host::control(org, "org_admin.grant", role()).await.map_err(|_| anyhow::anyhow!("grant admin"))?;
        let member = RefCell::new(Rc::new(token));
        let access = async || {
            let current = Rc::clone(&member.borrow());
            host::control_response_as(org, "project.list", json!({}), &current).await
        };
        ensure!(access().await?.status() == StatusCode::OK, "member cannot list projects");
        sleep(Duration::from_secs(61)).await;
        let before = restarts(org).await?;
        let aud = name::org_audience(&org.name);
        let start = Instant::now();
        let (promoted, pause) = (Cell::new(None), Cell::new(false));
        let mut times = json!({});
        let (signed, written) = (Progress::default(), Progress::default());
        let (mut logins, mut writes, mut checks) = (vec![], vec![], vec![]);
        let (mut sessions, mut confirmed) = (vec![], vec![]);
        let sign_in = traffic(start, SIGN_IN, &signed, &pause, &promoted, (&mut logins, &mut sessions),
            async |i: usize, stage: &Stage| {
                let (email, password) = &users[i % users.len()];
                let body = json!({"email":email,"password":password.expose_secret(),"aud":aud});
                stage.set("identity port-forward");
                let (status, text) = host::identity_post(client, PASSWORD_SESSION_PATH, "", &body).await?;
                if status != StatusCode::OK { return Ok((status, None)); }
                stage.set("decode session");
                let session: SessionResponse = serde_json::from_str(&text)?;
                if session.sub == id { member.replace(Rc::new(session.access_token)); }
                Ok((status, Some(session.renewal_token)))
            });
        let write = traffic(start, WRITE, &written, &pause, &promoted, (&mut writes, &mut confirmed),
            async |i: usize, stage: &Stage| {
                let key = format!("p{i}");
                stage.set("owner token renewal");
                let token = org.token().await?;
                stage.set("web transport");
                let response = host::control_response_as(org, "project.create", json!({"project":key}), &token).await?;
                let status = response.status();
                let ok = status == StatusCode::OK && serde_json::from_slice::<Value>(
                    &common::response_body(response).await?)?[0]["value"]["project"] == key;
                Ok((status, ok.then_some(key)))
            });
        let failover = async {
            until(COMMAND_DEADLINE, "ten successes per operation", async || {
                Ok((signed.successes.get() >= 10 && written.successes.get() >= 10).then_some(()))
            }).await?;
            ensure!(system_primary_pod(&pods).await? == old, "primary changed before deletion");
            let uid = pods.get_metadata(old).await?.metadata.uid.context("primary UID")?;
            let revoked = host::control(org, "org_admin.revoke", role()).await.map_err(|_| anyhow::anyhow!("revoke admin"))?;
            ensure!(revoked["org_admin"] == false, "missing revocation confirmation");
            let deleted = Instant::now();
            pods.delete(old, &DeleteParams {grace_period_seconds: Some(0), ..Default::default()}).await?;
            times["delete_ms"] = json!(deleted.duration_since(start).as_millis());
            until(COMMAND_DEADLINE, "system failover and sustained recovery", async || {
                let db = clusters.get(SYSTEM_CLUSTER).await?;
                let primary = db.data["status"]["currentPrimary"].as_str().filter(|p| *p != old);
                if primary.is_some() && promoted.get().is_none() {
                    promoted.set(Some(start.elapsed().as_millis()));
                    times["primary_ms"] = json!(deleted.elapsed().as_millis());
                    signed.successes.set(0);
                    written.successes.set(0);
                }
                let ready = primary.is_some() && ready_instances(&db, &pods, instances, &uid).await?;
                if ready && times["ready_ms"].is_null() { times["ready_ms"] = json!(deleted.elapsed().as_millis()); }
                // Drain overlapping requests before deciding whether the last twenty starts succeeded.
                pause.set(ready && signed.successes.get() >= 20 && written.successes.get() >= 20);
                let drained = pause.get() && signed.pending.get() == 0 && written.pending.get() == 0;
                let mut refused = false;
                let (check, accepted) = attempt(start, async |_: &Stage| {
                    let status = access().await?.status();
                    refused = status == StatusCode::FORBIDDEN;
                    Ok((status, status.is_success().then_some(())))
                }).await;
                checks.push(check);
                ensure!(accepted.is_none(), "revoked member listed projects");
                if drained && refused {
                    ensure!(Some(system_primary_pod(&pods).await?.as_str()) == primary, "primary label disagrees");
                    return Ok(Some(()));
                }
                if drained { pause.set(false); }
                Ok(None)
            }).await
        };
        let outcome = tokio::select! {
            () = sign_in => unreachable!(),
            () = write => unreachable!(),
            outcome = failover => outcome,
        };
        let after = restarts(org).await?;
        let mut renewed = 0;
        if outcome.is_ok() {
            for renewal in &sessions {
                // At most twenty requests per source per minute, including the last sign-ins.
                sleep(Duration::from_millis(3200)).await;
                let body = json!({"renewal_token":renewal,"aud":aud});
                let request = host::identity_post(client, PASSWORD_RENEW_PATH, "", &body);
                if matches!(timeout(LIMIT, request).await, Ok(Ok((StatusCode::OK, _)))) {
                    renewed += 1;
                }
            }
        }
        let mut summary = json!({"sign_in":metrics(&logins, SIGN_IN),"write":metrics(&writes, WRITE),
            "cluster":times,"renewed":renewed,"restarts":{"before":before,"after":after}});
        for (key, value) in summary.as_object().context("summary")? { eprintln!("{key} {value}"); }
        summary["attempts"] = json!({"sign_in":logins,"write":writes,"access":checks});
        if let Ok(run) = common::failure::result_path("") {
            let dir = run.parent().context("journey results")?.join("system-failover");
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join("summary.json"), serde_json::to_vec_pretty(&summary)?)?;
        }
        outcome?;
        for group in ["identity","control"] {
            ensure!(before[group] == after[group], "{group} restarted");
        }
        let db = &mut org.cluster.observe_system().await?.connection;
        let streaming: Vec<String> = sqlx::query_scalar("SELECT application_name FROM pg_stat_replication WHERE state = 'streaming'")
            .fetch_all(&mut *db).await?;
        let replicas = pods.list(&ListParams::default().labels(&format!(
            "cnpg.io/cluster={SYSTEM_CLUSTER},cnpg.io/instanceRole=replica"))).await?;
        ensure!(u64::try_from(replicas.items.len())? == instances - 1 &&
            replicas.items.iter().all(|p| streaming.contains(&p.name_any())), "missing streaming replicas");
        let projects: Vec<String> = sqlx::query_scalar("SELECT id FROM registry.project WHERE org = $1")
            .bind(org.name.as_str()).fetch_all(db).await?;
        for key in confirmed { ensure!(projects.contains(&key), "lost confirmed project {key}"); }
        ensure!(renewed == sessions.len(), "renewed {renewed} of {} sessions", sessions.len());
        Ok(())
    }
}
