//! Bounded platform Job execution and observation.
use anyhow::{Context as _, ensure};
use serde::Deserialize as _;
use serde_json::{Value, json};
use std::time::Duration;

use futures_util::{AsyncReadExt as _, TryStreamExt as _};
use k8s_openapi::api::{
    batch::v1::Job,
    core::v1::{ConfigMap, Pod},
};
use kube::{
    Api,
    api::{
        DeleteParams, ListParams, LogParams, Patch, PatchParams, PostParams, Preconditions,
        PropagationPolicy, WatchEvent, WatchParams,
    },
};
use wamn_kubernetes_client::{
    Error,
    client::{KubernetesApi, REQUEST_TIMEOUT, ServiceAccountIdentity, status_matches, wait_named},
    failure,
};

use crate::Target;

/// Default deadline for operation Jobs, even if the caller exits.
pub const WORKER_JOB_DEADLINE: Duration = Duration::from_mins(15);

/// Seconds that Kubernetes retains completed operation and provisioning Jobs.
pub const JOB_TTL: i32 = 3600;

/// Leave time for the worker to report its result before the Job stops.
pub(crate) const JOB_RESULT_TIME: Duration = Duration::from_secs(5);

/// Annotation that names the operation Job command.
pub const OPERATION_ANNOTATION: &str = "wamn.dev/operation";
/// Annotation that binds an operation Job to its project and environment.
pub const TARGET_ANNOTATION: &str = "wamn.dev/operation-target";
/// Operation command for environment worker Jobs.
pub const ENV_OPERATION: &str = "env";
/// Operation command for capture-gap recovery Jobs.
pub const RECOVER_OPERATION: &str = "recover";
/// Mounted input file for an operation Job.
pub const REQUEST_FILE: &str = "/etc/wamn/request/request.json";

/// Return the deadline of the running operation Job bound to the reviewed token.
pub async fn credential_expiry(
    api: &KubernetesApi,
    account: &ServiceAccountIdentity,
    operation: &str,
    coordinate: Option<&str>,
) -> Result<Option<i64>, Error> {
    let (Some(pod_name), Some(pod_uid)) = (&account.pod_name, &account.pod_uid) else {
        return Ok(None);
    };
    let pods = Api::<Pod>::namespaced(api.client(), &account.namespace);
    let Some(pod) = tokio::time::timeout(REQUEST_TIMEOUT, pods.get_opt(pod_name))
        .await
        .map_err(|error| failure("read credential pod", pod_name, error))?
        .map_err(|error| failure("read credential pod", pod_name, error))?
    else {
        return Ok(None);
    };
    if pod.metadata.uid.as_ref() != Some(pod_uid)
        || pod.metadata.deletion_timestamp.is_some()
        || pod
            .spec
            .as_ref()
            .and_then(|spec| spec.service_account_name.as_ref())
            != Some(&account.name)
    {
        return Ok(None);
    }
    let Some(owner) = pod
        .metadata
        .owner_references
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|owner| {
            owner.api_version == "batch/v1" && owner.kind == "Job" && owner.controller == Some(true)
        })
    else {
        return Ok(None);
    };
    let jobs = Api::<Job>::namespaced(api.client(), &account.namespace);
    let Some(job) = tokio::time::timeout(REQUEST_TIMEOUT, jobs.get_opt(&owner.name))
        .await
        .map_err(|error| failure("read credential Job", &owner.name, error))?
        .map_err(|error| failure("read credential Job", &owner.name, error))?
    else {
        return Ok(None);
    };
    let annotation = |key| {
        job.metadata
            .annotations
            .as_ref()?
            .get(key)
            .map(String::as_str)
    };
    if job.metadata.uid.as_ref() != Some(&owner.uid)
        || job.metadata.deletion_timestamp.is_some()
        || annotation(OPERATION_ANNOTATION) != Some(operation)
        || coordinate.is_some_and(|value| annotation(TARGET_ANNOTATION) != Some(value))
        || state(&job) != State::Running
    {
        return Ok(None);
    }
    let start = job.status.and_then(|status| status.start_time);
    let duration = job.spec.and_then(|spec| spec.active_deadline_seconds);
    Ok(start.zip(duration).and_then(|(start, duration)| {
        let max = i64::try_from(WORKER_JOB_DEADLINE.as_secs()).ok()?;
        let deadline = start.0.as_second().checked_add(duration)?;
        let now = std::time::SystemTime::UNIX_EPOCH.elapsed().ok()?.as_secs();
        (duration > 0 && duration <= max && deadline > i64::try_from(now).ok()?).then_some(deadline)
    }))
}

/// The wamn Job identity matches the stock host. The group grants access to mounted volumes.
fn pod_security_context() -> Value {
    json!({
        "runAsNonRoot": true,
        "runAsUser": 65532,
        "runAsGroup": 65532,
        "fsGroup": 65532,
        "seccompProfile": {"type": "RuntimeDefault"},
    })
}

/// The container settings required for a wamn Job under restricted pod security.
fn container_security_context() -> Value {
    json!({"allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]}})
}

/// Provisional resource requests and memory limit for a wamn Job container.
fn container_resources() -> Value {
    json!({"requests":{"cpu":"100m","memory":"256Mi"},"limits":{"memory":"2Gi"}})
}

pub fn manifest(name: &str, image: &str, command: &[&str], arguments: &[&str]) -> Value {
    json!({"apiVersion":"batch/v1", "kind":"Job", "metadata":{"name":name},
        "spec":{"suspend":true, "backoffLimit":0, "activeDeadlineSeconds":WORKER_JOB_DEADLINE.as_secs(),
            "template":{"metadata":{"labels":{"app.kubernetes.io/component":"wamn-worker"}},
                "spec":{"restartPolicy":"Never", "automountServiceAccountToken":false,
                "securityContext":pod_security_context(),
                "containers":[{"name":"operation", "image":image, "command":command, "args":arguments,
                    "securityContext":container_security_context(), "resources":container_resources(),
                    "env":[], "volumeMounts":[]}],
                "volumes":[]}}}})
}

fn name(job: &Value) -> &str {
    job["metadata"]["name"].as_str().expect("platform Job name")
}

pub fn container(job: &mut Value) -> &mut Value {
    &mut job["spec"]["template"]["spec"]["containers"][0]
}

pub fn environment(job: &mut Value, values: &[(&str, &str)]) {
    let env = container(job)["env"].as_array_mut().unwrap();
    env.extend(
        values
            .iter()
            .map(|(name, value)| json!({"name":name,"value":value})),
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Pending,
    Running,
    Succeeded,
    Failed,
}

fn state(job: &Job) -> State {
    let Some(status) = &job.status else {
        return State::Pending;
    };
    let has = |type_: &str| {
        status.conditions.as_ref().is_some_and(|conditions| {
            conditions
                .iter()
                .any(|condition| condition.type_ == type_ && condition.status == "True")
        })
    };
    if has("Failed") {
        State::Failed
    } else if has("Complete") {
        State::Succeeded
    } else if status.active.unwrap_or(0) > 0 {
        State::Running
    } else {
        State::Pending
    }
}

/// Wait for a named Job to reach a terminal condition within the caller's deadline.
async fn wait(jobs: &Api<Job>, name: &str, timeout: Duration) -> anyhow::Result<()> {
    let result = wait_named(jobs, name, timeout, |job| {
        Ok(match job.as_ref().map(state) {
            Some(result @ (State::Succeeded | State::Failed)) => Some(result),
            _ => None,
        })
    })
    .await?;
    ensure!(
        result == State::Succeeded,
        "Job {}/{name} failed",
        jobs.resource_url()
    );
    Ok(())
}

fn unfinished_worker(job: &Job) -> bool {
    job.metadata
        .annotations
        .as_ref()
        .is_some_and(|annotations| annotations.contains_key(OPERATION_ANNOTATION))
        && matches!(state(job), State::Pending | State::Running)
}

/// Wait until all operation Jobs in an environment finish, including failed Jobs.
pub(crate) async fn wait_for_workers(api: &KubernetesApi, namespace: &str) -> anyhow::Result<()> {
    let jobs = Api::<Job>::namespaced(api.client(), namespace);
    tokio::time::timeout(WORKER_JOB_DEADLINE + REQUEST_TIMEOUT, async {
        loop {
            let listed = jobs.list(&ListParams::default()).await?;
            if !listed.items.iter().any(unfinished_worker) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .context("worker Jobs did not finish")?
}

/// Wait for a submitted Job to succeed.
///
/// # Errors
/// Returns an error if the Job fails, the deadline expires, or Kubernetes returns an error.
pub async fn wait_submitted(
    api: &KubernetesApi,
    name: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    let jobs = Api::<Job>::namespaced(api.client(), &api.namespace);
    wait(&jobs, name, timeout).await
}

async fn clear(jobs: &Api<Job>, name: &str) -> anyhow::Result<()> {
    loop {
        let Some(job) = jobs.get_opt(name).await? else {
            return Ok(());
        };
        if matches!(state(&job), State::Succeeded | State::Failed)
            && job.metadata.deletion_timestamp.is_none()
        {
            let uid = job.metadata.uid.context("Job UID is absent")?;
            let options = DeleteParams {
                propagation_policy: Some(PropagationPolicy::Foreground),
                preconditions: Some(Preconditions {
                    uid: Some(uid),
                    resource_version: None,
                }),
                ..DeleteParams::default()
            };
            match jobs.delete(name, &options).await {
                Ok(_) => {}
                Err(error)
                    if status_matches(&error, 409, "Conflict")
                        || status_matches(&error, 404, "NotFound") => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("remove Job {}/{name}", jobs.resource_url()));
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Run one Job under its fixed name and return the UID of the completed run.
pub async fn run_exclusive(
    target: &Target,
    manifest: &Value,
    timeout: Duration,
) -> anyhow::Result<String> {
    let name = name(manifest);
    let namespace = &target.namespace;
    let jobs = Api::<Job>::namespaced(target.client.client(), namespace);
    let job = Job::deserialize(manifest).context("decode Job manifest")?;
    let created = tokio::time::timeout(timeout, async {
        loop {
            clear(&jobs, name).await?;
            match jobs.create(&PostParams::default(), &job).await {
                Ok(job) => return Ok(job),
                Err(error) if status_matches(&error, 409, "AlreadyExists") => {}
                Err(error) => return Err(error.into()),
            }
        }
    })
    .await
    .map_err(anyhow::Error::from)
    .flatten()
    .with_context(|| format!("start Job {namespace}/{name}"))?;
    let uid = created.metadata.uid.context("Job UID is absent")?;
    let version = created
        .metadata
        .resource_version
        .context("Job resource version is absent")?;
    tokio::time::timeout(timeout, wait_instance(&jobs, name, &uid, version))
        .await
        .with_context(|| format!("wait for Job {namespace}/{name}"))??;
    Ok(uid)
}

/// Run a generated Job and return its name and UID after it succeeds.
pub async fn run(
    target: &Target,
    namespace: &str,
    manifest: &Value,
    timeout: Duration,
    start_context: impl FnOnce() -> String,
) -> anyhow::Result<(String, String)> {
    let jobs = Api::<Job>::namespaced(target.client.client(), namespace);
    let job = Job::deserialize(manifest).context("decode Job manifest")?;
    let created = tokio::time::timeout(REQUEST_TIMEOUT, jobs.create(&PostParams::default(), &job))
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result.map_err(anyhow::Error::from))
        .with_context(start_context)?;
    let name = created.metadata.name.context("Job name is absent")?;
    let uid = created.metadata.uid.context("Job UID is absent")?;
    wait(&jobs, &name, timeout).await?;
    Ok((name, uid))
}

/// Run a generated Job and read its successful container's termination message.
pub async fn run_with_termination_message(
    target: &Target,
    manifest: &Value,
    timeout: Duration,
) -> anyhow::Result<String> {
    let container = manifest["spec"]["template"]["spec"]["containers"][0]["name"]
        .as_str()
        .context("Job has no container name")?;
    let namespace = &target.namespace;
    let (name, uid) = run(target, namespace, manifest, timeout, || {
        format!("start Job in {namespace}")
    })
    .await?;
    let pods = Api::<Pod>::namespaced(target.client.client(), &target.namespace);
    let params = ListParams::default().labels(&format!("batch.kubernetes.io/controller-uid={uid}"));
    let result = tokio::time::timeout(REQUEST_TIMEOUT, pods.list(&params)).await??;
    result
        .items
        .into_iter()
        .filter(|pod| {
            pod.metadata
                .owner_references
                .as_ref()
                .is_some_and(|owners| {
                    owners.iter().any(|owner| {
                        owner.controller == Some(true) && owner.kind == "Job" && owner.uid == uid
                    })
                })
        })
        .filter_map(|pod| pod.status.and_then(|status| status.container_statuses))
        .flatten()
        .filter(|status| status.name == container)
        .filter_map(|status| status.state.and_then(|state| state.terminated))
        .filter(|state| state.exit_code == 0)
        .find_map(|state| state.message.filter(|message| !message.is_empty()))
        .with_context(|| format!("Job {}/{name} returned no result", target.namespace))
}

async fn wait_instance(
    jobs: &Api<Job>,
    name: &str,
    uid: &str,
    mut version: String,
) -> anyhow::Result<()> {
    let path = jobs.resource_url();
    let selector = format!("metadata.name={name}");
    let list = ListParams::default().fields(&selector);
    let inspect = |job: &Job| match state(job) {
        State::Succeeded => Ok(true),
        State::Failed => anyhow::bail!("Job {path}/{name} failed"),
        State::Pending | State::Running => Ok(false),
    };
    loop {
        let found = jobs
            .list(&list)
            .await
            .with_context(|| format!("read Job {path}/{name}"))?;
        let Some(job) = found
            .items
            .first()
            .filter(|job| job.metadata.uid.as_deref() == Some(uid))
        else {
            break;
        };
        if inspect(job)? {
            return Ok(());
        }
        version = found
            .metadata
            .resource_version
            .context("Job list resource version is absent")?;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    // Replay events for the previous UID if another caller already replaced the Job.
    ensure!(
        !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit()),
        "invalid resource version for Job {path}/{name}"
    );
    let watch = WatchParams::default()
        .fields(&selector)
        .timeout(1)
        .disable_bookmarks();
    let events = jobs
        .watch(&watch, &version)
        .await
        .with_context(|| format!("watch Job {path}/{name}"))?;
    let mut events = std::pin::pin!(events);
    while let Some(event) = events
        .try_next()
        .await
        .with_context(|| format!("watch Job {path}/{name}"))?
    {
        match event {
            WatchEvent::Added(job) | WatchEvent::Modified(job) | WatchEvent::Deleted(job) => {
                if job.metadata.uid.as_deref() == Some(uid) && inspect(&job)? {
                    return Ok(());
                }
            }
            WatchEvent::Error(status) => {
                return Err(kube::Error::Api(status.boxed()))
                    .with_context(|| format!("watch Job {path}/{name}"));
            }
            WatchEvent::Bookmark(_) => {}
        }
    }
    anyhow::bail!("Job {path}/{name} disappeared before completion could be verified")
}

/// Installed worker image and its public component configuration.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worker {
    pub image: String,
    pub configuration: String,
    pub service_account: String,
}

fn input_name(job: &str) -> String {
    format!("{job}-input")
}

async fn delete_operation_job(
    jobs: &Api<Job>,
    name: &str,
    preconditions: Option<Preconditions>,
) -> anyhow::Result<()> {
    let options = DeleteParams {
        propagation_policy: Some(PropagationPolicy::Background),
        preconditions,
        ..DeleteParams::default()
    };
    tokio::time::timeout(REQUEST_TIMEOUT, jobs.delete(name, &options)).await??;
    Ok(())
}

/// Submit one bounded operation Job. The caller has already authorized its target.
pub async fn submit(api: &KubernetesApi, job: &mut Value, request: &str) -> anyhow::Result<Value> {
    let input = input_name(name(job));
    let (request_directory, request_filename) = REQUEST_FILE
        .rsplit_once('/')
        .expect("operation request file has a directory");
    job["spec"]["template"]["spec"]["volumes"]
        .as_array_mut()
        .expect("Job volumes")
        .push(json!({"name":"request","configMap":{"name":input}}));
    container(job)["volumeMounts"]
        .as_array_mut()
        .expect("operation volume mounts")
        .push(json!({"name":"request","mountPath":request_directory,"readOnly":true}));
    let jobs = Api::<Job>::namespaced(api.client(), &api.namespace);
    let name = name(job);
    let created = {
        let manifest = Job::deserialize(&*job).context("decode operation Job")?;
        tokio::time::timeout(
            REQUEST_TIMEOUT,
            jobs.create(&PostParams::default(), &manifest),
        )
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result.map_err(anyhow::Error::from))
    };
    let uid = match created {
        Ok(job) => {
            ensure!(
                job.metadata.name.as_deref() == Some(name),
                "Kubernetes returned a different Job"
            );
            job.metadata.uid.context("Job UID is absent")?
        }
        Err(error) => {
            if !matches!(
                error.downcast_ref::<kube::Error>(),
                Some(kube::Error::Api(_))
            ) {
                let _ = delete_operation_job(&jobs, name, None).await;
            }
            return Err(error).with_context(|| format!("create Job {name}"));
        }
    };
    let input_created = {
        let inputs = Api::<ConfigMap>::namespaced(api.client(), &api.namespace);
        let manifest = serde_json::from_value::<ConfigMap>(json!({
            "metadata":{"name":input,"ownerReferences":[{
                "apiVersion":"batch/v1","kind":"Job","name":name,"uid":uid
            }]},
            "immutable":true,"data":{request_filename:request}
        }))?;
        tokio::time::timeout(
            REQUEST_TIMEOUT,
            inputs.create(&PostParams::default(), &manifest),
        )
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result.map_err(anyhow::Error::from))
    };
    if let Err(error) = input_created {
        let preconditions = Preconditions {
            uid: Some(uid),
            resource_version: None,
        };
        if let Err(delete_error) = delete_operation_job(&jobs, name, Some(preconditions)).await {
            tracing::warn!(job = name, %delete_error, "delete Job after input creation failed");
        }
        return Err(error).with_context(|| format!("create input for Job {name}"));
    }
    let started = {
        let patch = json!({"metadata":{"uid":uid},"spec":{"suspend":false}});
        tokio::time::timeout(
            REQUEST_TIMEOUT,
            jobs.patch(name, &PatchParams::default(), &Patch::Merge(&patch)),
        )
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result.map_err(anyhow::Error::from))
    };
    if let Err(error) = started {
        let current = match tokio::time::timeout(REQUEST_TIMEOUT, jobs.get(name)).await {
            Ok(Ok(current)) if current.metadata.uid.as_deref() == Some(&uid) => Some(current),
            _ => None,
        };
        let confirmed_started = current
            .as_ref()
            .is_some_and(|job| job.spec.as_ref().and_then(|spec| spec.suspend) == Some(false));
        if !confirmed_started {
            let preconditions = Preconditions {
                uid: Some(uid),
                resource_version: current.and_then(|job| job.metadata.resource_version),
            };
            if let Err(delete_error) = delete_operation_job(&jobs, name, Some(preconditions)).await
            {
                tracing::warn!(job = name, %delete_error, "delete Job after start failed");
            }
            return Err(error).with_context(|| format!("start Job {name}"));
        }
    }
    Ok(json!({"job":name}))
}

/// Read the Job that controls the current worker Pod.
pub async fn current(api: &KubernetesApi) -> anyhow::Result<Value> {
    // Operation Pods use the default hostname, which Kubernetes sets to the Pod name.
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .context("read operation Pod hostname")?;
    let pod = hostname.trim();
    ensure!(kubernetes_name(pod), "invalid operation Pod name");
    let namespace = &api.namespace;
    let pods = Api::<Pod>::namespaced(api.client(), namespace);
    let pod = tokio::time::timeout(REQUEST_TIMEOUT, pods.get(pod)).await??;
    let owner = pod
        .metadata
        .owner_references
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|owner| {
            owner.controller == Some(true) && owner.api_version == "batch/v1" && owner.kind == "Job"
        })
        .context("operation Pod has no controlling Job")?;
    let name = &owner.name;
    ensure!(kubernetes_name(name), "invalid operation Job name");
    let jobs = Api::<Job>::namespaced(api.client(), namespace);
    let job = tokio::time::timeout(REQUEST_TIMEOUT, jobs.get_opt(name))
        .await??
        .context("operation Job is absent")?;
    ensure!(
        job.metadata.uid.as_deref() == Some(&owner.uid),
        "operation Job {namespace}/{name} UID does not match its Pod's owner"
    );
    Ok(serde_json::to_value(job)?)
}

/// A refused observation never reveals a Job outside the authorized target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationErrorType {
    InvalidName,
    NotFound,
}

#[derive(Debug)]
pub struct ObservationError {
    pub type_: ObservationErrorType,
}
impl std::fmt::Display for ObservationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "operation observation refused: {:?}", self.type_)
    }
}
impl std::error::Error for ObservationError {}

/// Observe only Jobs that belong to the authorized environment and operation set.
pub async fn observe(
    api: &KubernetesApi,
    name: &str,
    target: &str,
    operations: &[&str],
) -> anyhow::Result<Value> {
    let namespace = &api.namespace;
    let id = name.strip_prefix("op-");
    if !kubernetes_name(name) || id.is_none_or(|id| uuid::Uuid::parse_str(id).is_err()) {
        return Err(ObservationError {
            type_: ObservationErrorType::InvalidName,
        }
        .into());
    }
    let jobs = Api::<Job>::namespaced(api.client(), namespace);
    let job = tokio::time::timeout(REQUEST_TIMEOUT, jobs.get_opt(name))
        .await??
        .ok_or(ObservationError {
            type_: ObservationErrorType::NotFound,
        })?;
    let annotations = job.metadata.annotations.as_ref();
    let annotation = |key| {
        annotations
            .and_then(|values| values.get(key))
            .map(String::as_str)
    };
    if annotation(TARGET_ANNOTATION) != Some(target)
        || annotation(OPERATION_ANNOTATION).is_none_or(|operation| !operations.contains(&operation))
    {
        return Err(ObservationError {
            type_: ObservationErrorType::NotFound,
        }
        .into());
    }
    let uid = job.metadata.uid.as_deref().context("Job UID is absent")?;
    let uid = uuid::Uuid::parse_str(uid)
        .context("Job UID is invalid")?
        .to_string();
    let pods = Api::<Pod>::namespaced(api.client(), namespace);
    let params = ListParams::default()
        .labels(&format!("batch.kubernetes.io/controller-uid={uid}"))
        .limit(1);
    let result = tokio::time::timeout(REQUEST_TIMEOUT, pods.list(&params)).await??;
    let mut log = String::new();
    if let Some(pod) = result.items.first() {
        let owned = pod
            .metadata
            .owner_references
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|owner| owner.uid == uid && owner.kind == "Job");
        let container = job
            .spec
            .as_ref()
            .and_then(|spec| spec.template.spec.as_ref())
            .and_then(|spec| spec.containers.first())
            .map(|container| container.name.as_str());
        let started = pod
            .status
            .as_ref()
            .and_then(|status| status.container_statuses.as_deref())
            .unwrap_or_default()
            .iter()
            .any(|status| {
                Some(status.name.as_str()) == container
                    && status
                        .state
                        .as_ref()
                        .is_none_or(|state| state.waiting.is_none())
            });
        if owned && started {
            let pod = pod
                .metadata
                .name
                .as_deref()
                .filter(|name| kubernetes_name(name))
                .context("pod name is invalid")?;
            log = tokio::time::timeout(REQUEST_TIMEOUT, pod_log(&pods, pod)).await??;
        }
    }
    Ok(json!({"job":name,"state":state(&job),"log":log}))
}

async fn pod_log(pods: &Api<Pod>, name: &str) -> anyhow::Result<String> {
    const LIMIT: usize = 32 * 1024;
    let params = LogParams {
        container: Some("operation".into()),
        tail_lines: Some(100),
        limit_bytes: Some(i64::try_from(LIMIT)?),
        ..LogParams::default()
    };
    let mut log = Vec::new();
    pods.log_stream(name, &params)
        .await?
        .take(LIMIT as u64)
        .read_to_end(&mut log)
        .await?;
    let mut text = String::from_utf8_lossy(&log).into_owned();
    while text.len() > LIMIT {
        text.pop();
    }
    Ok(text)
}

fn kubernetes_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.as_bytes()[name.len() - 1].is_ascii_alphanumeric()
}

#[cfg(test)]
mod tests {
    use super::{ENV_OPERATION, Job, OPERATION_ANNOTATION, unfinished_worker};
    use k8s_openapi::api::batch::v1::{JobCondition, JobStatus};

    #[test]
    fn shutdown_waits_only_for_unfinished_operation_jobs() {
        let mut job = Job::default();
        assert!(!unfinished_worker(&job));
        job.metadata.annotations =
            Some([(OPERATION_ANNOTATION.into(), ENV_OPERATION.into())].into());
        assert!(unfinished_worker(&job));
        job.status = Some(JobStatus {
            active: Some(1),
            ..Default::default()
        });
        assert!(unfinished_worker(&job));
        for outcome in ["Complete", "Failed"] {
            job.status = Some(JobStatus {
                conditions: Some(vec![JobCondition {
                    type_: outcome.into(),
                    status: "True".into(),
                    ..Default::default()
                }]),
                ..Default::default()
            });
            assert!(!unfinished_worker(&job));
        }
    }
}
