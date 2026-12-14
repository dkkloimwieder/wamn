use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write as _;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use futures_util::StreamExt as _;
use k8s_openapi::api::{
    apps::v1::{Deployment, ReplicaSet},
    core::v1::Pod,
    discovery::v1::EndpointSlice,
};
use kube::{
    Api, ResourceExt as _,
    api::{ApiResource, DynamicObject, ListParams, WatchEvent, WatchParams},
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{sleep, timeout},
};
use wamn_env::app_chart::plan::workload_name;
use wamn_registry::{name, resource_names::app_release_name};

use super::{
    common::{
        self, Env, PLATFORM,
        host::{FIXTURE, runtime},
    },
    now,
};

#[derive(Serialize)]
pub(super) struct Event {
    pub time: i64,
    pub object: &'static str,
    pub name: String,
    // A null change means that the object disappeared.
    pub change: Value,
}

pub(super) struct Recorder {
    pub events: Vec<Event>,
    current: BTreeMap<&'static str, BTreeMap<String, usize>>,
    file: File,
    tasks: JoinSet<Result<()>>,
    updates: mpsc::UnboundedReceiver<Event>,
    count: usize,
    stable_from: Option<i64>,
}

impl Recorder {
    pub async fn start(env: &Env, count: usize, file: File) -> Result<Self> {
        let ns = env.namespace();
        let client = &env.org.cluster.client;
        let t = &env.triple;
        let deployment = name::host_deployment_name(&name::env_host_name(&t.org, &t.env));
        let service = workload_name(&app_release_name(
            &t.org,
            &t.project,
            &t.env,
            &FIXTURE.parse()?,
        ));
        let database = common::active_project_cluster(&env.org.cluster, t).await?;
        let api = |resource| Api::namespaced_with(client.clone(), &ns, &resource);
        let deployments = api(ApiResource::erase::<Deployment>(&()));
        let host: DynamicObject = deployments.get(&deployment).await?;
        let selector = host.data["spec"]["selector"]["matchLabels"]
            .as_object()
            .context("host labels")?
            .iter()
            .map(|(k, v)| Ok(format!("{k}={}", v.as_str().context("label")?)))
            .collect::<Result<Vec<_>>>()?
            .join(",");
        let pods = api(ApiResource::erase::<Pod>(&()));
        let named = |name: &str| ListParams::default().fields(&format!("metadata.name={name}"));
        let hosts = || ListParams::default().labels(&selector);
        let (tx, updates) = mpsc::unbounded_channel();
        let mut tasks = JoinSet::new();
        for (object, api, params) in [
            ("Deployment", deployments, named(&deployment)),
            (
                "ReplicaSet",
                api(ApiResource::erase::<ReplicaSet>(&())),
                hosts(),
            ),
            ("Pod", pods.clone(), hosts()),
            (
                "Host",
                runtime(client, PLATFORM, "Host", "hosts"),
                ListParams::default(),
            ),
            (
                "Workload",
                runtime(client, &ns, "Workload", "workloads"),
                ListParams::default(),
            ),
            (
                "WorkloadDaemonSet",
                runtime(client, &ns, "WorkloadDaemonSet", "workloaddaemonsets"),
                named(&service),
            ),
            (
                "EndpointSlice",
                api(ApiResource::erase::<EndpointSlice>(&())),
                ListParams::default().labels(&format!("kubernetes.io/service-name={service}")),
            ),
            (
                "Cluster",
                common::postgres_clusters(client, &ns),
                named(&database),
            ),
            (
                "DatabasePod",
                pods,
                ListParams::default().labels(&format!(
                    "cnpg.io/cluster={database},cnpg.io/podRole=instance"
                )),
            ),
        ] {
            let (tx, ns, service) = (tx.clone(), ns.clone(), service.clone());
            tasks.spawn(async move {
                watch(object, &api, &params, &ns, &service, &tx)
                    .await
                    .context(object)
            });
        }
        Ok(Self {
            events: Vec::new(),
            current: BTreeMap::new(),
            file,
            tasks,
            updates,
            count,
            stable_from: None,
        })
    }

    fn objects(&self, object: &str) -> impl Iterator<Item = &Value> {
        self.current
            .get(object)
            .into_iter()
            .flat_map(BTreeMap::values)
            .map(|i| &self.events[*i].change)
    }

    pub fn pod_ids(&self) -> Vec<String> {
        self.objects("Pod")
            .filter_map(|p| p["uid"].as_str().map(str::to_owned))
            .collect()
    }

    fn healthy(&self) -> bool {
        let n = self.count;
        let Some(d) = self.objects("Deployment").next() else {
            return false;
        };
        if self.objects("ObserverGap").next().is_some()
            || d["generation"] != d["observed"]
            || ["desired", "replicas", "updated", "ready", "available"]
                .iter()
                .any(|k| d[*k] != n)
        {
            return false;
        }
        let Some(db) = self.objects("Cluster").next() else {
            return false;
        };
        if db["phase"] != "Cluster in healthy state"
            || db["ready"] != "True"
            || db["instances"] != db["readyInstances"]
            || db["instances"] != self.objects("DatabasePod").count()
            || db["instances"] == 0
            || !self
                .objects("DatabasePod")
                .all(|p| p["ready"] == "True" && p["deletion"].is_null())
        {
            return false;
        }
        let ips: BTreeSet<_> = self
            .objects("Pod")
            .filter_map(|p| p["ip"].as_str())
            .collect();
        let endpoints: Vec<_> = self.objects("EndpointSlice").flat_map(addresses).collect();
        ips.len() == n
            && self.objects("Pod").count() == n
            && self.objects("Pod").all(|p| {
                p["ready"] == "True"
                    && p["deletion"].is_null()
                    && p["start"].is_number()
                    && self.objects("Host").any(|h| {
                        h["ip"] == p["ip"]
                            && h["deletion"].is_null()
                            && h["id"].is_string()
                            && self.objects("Workload").any(|w| {
                                w["id"] == h["id"]
                                    && w["ready"] == "True"
                                    && w["deletion"].is_null()
                            })
                    })
            })
            && self
                .objects("WorkloadDaemonSet")
                .any(|s| s["ready"] == n && s["desired"] == n && s["updated"] == n)
            && endpoints.len() == n
            && endpoints.iter().all(|(_, ready)| *ready)
            && endpoints.iter().map(|(ip, _)| *ip).collect::<BTreeSet<_>>() == ips
    }

    async fn update(&mut self) -> Result<()> {
        let event = tokio::select! {
            result = self.tasks.join_next() => {
                let task=result.context("no observers")?;
                task.context("observer task failed")??;
                bail!("observer stopped");
            }
            event = self.updates.recv() => event.context("observers disconnected")?,
        };
        let objects = self.current.entry(event.object).or_default();
        let previous = objects.get(&event.name).map(|i| &self.events[*i].change);
        if previous.unwrap_or(&Value::Null) == &event.change {
            return Ok(());
        }
        if event.change.is_null() {
            objects.remove(&event.name);
        } else {
            objects.insert(event.name.clone(), self.events.len());
        }
        // Recovery clears the active gap without logging a second gap.
        if event.object != "ObserverGap" || !event.change.is_null() {
            writeln!(self.file, "{}", serde_json::to_string(&event)?)?;
        }
        let time = event.time;
        self.events.push(event);
        self.stable_from = self.healthy().then_some(time);
        Ok(())
    }

    pub async fn during<T>(&mut self, work: impl Future<Output = T>) -> Result<T> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                result=&mut work => return Ok(result),
                result=self.update()=>result?,
            }
        }
    }

    pub async fn settle(&mut self, old: &[String], setup: Option<&Env>) -> Result<i64> {
        if setup.is_some() {
            self.stable_from = self.healthy().then(now);
        }
        timeout(Duration::from_mins(15), async {
            loop {
                let Some(start) = self.stable_from.filter(|_| {
                    self.objects("Pod").all(|pod| old.iter().all(|id| pod["uid"] != *id))
                }) else {
                    self.update().await?;
                    continue;
                };
                if let Some(env) = setup {
                    let primary = self.objects("Cluster")
                        .find_map(|db| db["primary"].as_str())
                        .context("database primary")?.to_owned();
                    let pods = Api::namespaced(env.org.cluster.client.clone(), &env.namespace());
                    let params = kube::api::AttachParams::default().container("postgres");
                    let query = common::exec(&pods, &primary, &params, [
                        "psql", "-XAt", "--set=ON_ERROR_STOP=1", "--username=postgres",
                        "--dbname=postgres", "--command",
                        "SELECT EXISTS (SELECT FROM pg_catalog.pg_settings WHERE pending_restart)",
                    ]);
                    // The primary can restart while the host count takes effect.
                    if !self.during(query).await?.is_ok_and(|out| out.trim() == "f") {
                        self.stable_from = self.healthy().then(now);
                    }
                }
                if self.stable_from == Some(start) && now() - start >= 60_000 {
                    return Ok(start);
                }
                self.during(sleep(Duration::from_secs(1))).await?;
            }
        }).await.context("waiting for 60 seconds of stable state")?
    }
}

async fn watch(
    object: &'static str,
    api: &Api<DynamicObject>,
    params: &ListParams,
    ns: &str,
    service: &str,
    tx: &mpsc::UnboundedSender<Event>,
) -> Result<()> {
    let options = WatchParams {
        label_selector: params.label_selector.clone(),
        field_selector: params.field_selector.clone(),
        ..WatchParams::default()
    };
    let mut known = BTreeSet::new();
    let send = |object, name, change| {
        tx.send(Event {
            time: now(),
            object,
            name,
            change,
        })
        .map_err(|_| anyhow::anyhow!("recorder stopped"))
    };
    let mut version = String::new();
    let mut failed = false;
    loop {
        if failed {
            send("ObserverGap", object.to_owned(), json!({"object":object}))?;
            sleep(Duration::from_secs(1)).await;
        }
        if version.is_empty() {
            let Ok(list) = api.list(params).await else {
                failed = true;
                continue;
            };
            version = list.metadata.resource_version.context("list version")?;
            let mut present = BTreeSet::new();
            for item in list.items {
                if let Some(change) = project(object, &item, ns, service) {
                    present.insert(item.name_any());
                    send(object, item.name_any(), change)?;
                }
            }
            for name in known.difference(&present) {
                send(object, name.clone(), Value::Null)?;
            }
            known = present;
        }
        let stream = match api.watch(&options, &version).await {
            Ok(stream) => stream,
            Err(error) => {
                if expired(&error) {
                    version.clear();
                }
                failed = true;
                continue;
            }
        };
        if failed {
            send("ObserverGap", object.to_owned(), Value::Null)?;
        }
        failed = false;
        tokio::pin!(stream);
        while let Some(result) = stream.next().await {
            let (mut item, deleted) = match result {
                Ok(WatchEvent::Added(item) | WatchEvent::Modified(item)) => (item, false),
                Ok(WatchEvent::Deleted(item)) => (item, true),
                Ok(WatchEvent::Bookmark(mark)) => {
                    version = mark.metadata.resource_version;
                    continue;
                }
                Ok(WatchEvent::Error(_)) => {
                    version.clear();
                    failed = true;
                    break;
                }
                Err(error) => {
                    if expired(&error) {
                        version.clear();
                    }
                    failed = true;
                    break;
                }
            };
            version = item
                .metadata
                .resource_version
                .take()
                .context("watch version")?;
            let name = item.name_any();
            if let Some(change) = project(object, &item, ns, service) {
                known.insert(name.clone());
                send(object, name.clone(), change)?;
                if !deleted {
                    continue;
                }
            }
            if known.remove(&name) {
                send(object, name, Value::Null)?;
            }
        }
    }
}

fn expired(error: &kube::Error) -> bool {
    matches!(error,kube::Error::Api(status) if status.code==410)
}

fn timestamp(value: &Value) -> Option<i64> {
    Some(
        value
            .as_str()?
            .parse::<k8s_openapi::jiff::Timestamp>()
            .ok()?
            .as_millisecond(),
    )
}

pub fn addresses(slice: &Value) -> impl Iterator<Item = (&str, bool)> {
    slice["endpoints"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|e| {
            e["addresses"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|ip| (ip, e["ready"] != false))
        })
}

fn project(object: &str, item: &DynamicObject, ns: &str, service: &str) -> Option<Value> {
    let data = &item.data;
    let meta = &item.metadata;
    let spec = &data["spec"];
    let s = &data["status"];
    let conditions = || s["conditions"].as_array().into_iter().flatten();
    let ready = conditions()
        .find(|c| c["type"] == "Ready")
        .unwrap_or(&Value::Null);
    let mut fields = match object {
        "Deployment" | "ReplicaSet" => {
            let mut hash = DefaultHasher::new();
            spec["template"].hash(&mut hash);
            let image = spec["template"]["spec"]["containers"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["name"] == "host")
                .map(|c| &c["image"]);
            json!({"desired":spec["replicas"],"replicas":s["replicas"],"ready":s["readyReplicas"],
                "available":s["availableReplicas"],"unavailable":s["unavailableReplicas"],"updated":s["updatedReplicas"],
                "generation":meta.generation,"observed":s["observedGeneration"],"template":hash.finish(),"image":image,
                "strategy":spec["strategy"],"minReadySeconds":spec["minReadySeconds"].as_u64().unwrap_or(0),
                "terminationGracePeriodSeconds":spec["template"]["spec"]["terminationGracePeriodSeconds"]})
        }
        "Pod" | "DatabasePod" => {
            let container = if object == "Pod" { "host" } else { "postgres" };
            let c = s["containerStatuses"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["name"] == container)
                .unwrap_or(&Value::Null);
            let state = &c["state"];
            let digest = c["imageID"]
                .as_str()
                .and_then(|id| id.find("sha256:").map(|i| &id[i..]));
            json!({"node":spec["nodeName"],"ip":s["podIP"],"image":digest,"restarts":c["restartCount"],
                "start":timestamp(&state["running"]["startedAt"]).or_else(||timestamp(&state["terminated"]["startedAt"])),
                "end":timestamp(&state["terminated"]["finishedAt"]),"ready":ready["status"],"transition":timestamp(&ready["lastTransitionTime"])})
        }
        "Host" => {
            if data["environment"] != ns {
                return None;
            }
            json!({"id":data["hostId"],"ip":data["hostname"],"ready":ready["status"]})
        }
        "Workload" => {
            if !meta
                .owner_references
                .as_ref()?
                .iter()
                .any(|o| o.kind == "WorkloadDaemonSet" && o.name == service)
            {
                return None;
            }
            json!({"id":spec["hostId"],"ready":ready["status"]})
        }
        "WorkloadDaemonSet" => {
            json!({"desired":s["desiredHosts"],"ready":s["readyHosts"],"updated":s["updatedHosts"],"replicas":s["replicas"]})
        }
        "EndpointSlice" => {
            json!({"endpoints":data["endpoints"].as_array().into_iter().flatten().map(|e|{
            let c=&e["conditions"];
            json!({"addresses":e["addresses"],"ready":c["ready"],"serving":c["serving"],"terminating":c["terminating"]})
        }).collect::<Vec<_>>()})
        }
        "Cluster" => {
            json!({"primary":s["currentPrimary"],"phase":s["phase"],"ready":ready["status"],"instances":spec["instances"],
            "readyInstances":s["readyInstances"],"max_connections":spec["postgresql"]["parameters"]["max_connections"]})
        }
        _ => unreachable!(),
    };
    fields["uid"] = json!(meta.uid);
    fields["creation"] = json!(
        meta.creation_timestamp
            .as_ref()
            .map(|t| t.0.as_millisecond())
    );
    fields["deletion"] = json!(
        meta.deletion_timestamp
            .as_ref()
            .map(|t| t.0.as_millisecond())
    );
    Some(fields)
}
