//! Request path helpers: a second environment in one org, more API service callers,
//! host pods and Kubernetes waits.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use kube::api::{ApiResource, DeleteParams, DynamicObject, GroupVersionKind, ListParams};
use serde_json::Value;
use tokio::time::Instant;
use wamn_identity_protocol::PrincipalId;
use wamn_registry::Triple;

use super::host::{host_object, host_pods, ready};
use super::{CALLER_ROLE, Env, Org, PROJECT, Routes, env_document, failure, run};

/// How long a host pod takes to start again, and its workloads to be placed.
pub const RESTART_DEADLINE: Duration = Duration::from_secs(300);

/// Poll `check` once a second until it answers a value, or fail at `deadline`.
pub async fn until<T>(
    deadline: Duration,
    what: &str,
    check: impl AsyncFnMut() -> anyhow::Result<Option<T>>,
) -> anyhow::Result<T> {
    until_with_interval(deadline, Duration::from_secs(1), what, check).await
}

/// Poll at the supplied interval when a condition can last less than a second.
pub async fn until_with_interval<T>(
    deadline: Duration,
    interval: Duration,
    what: &str,
    mut check: impl AsyncFnMut() -> anyhow::Result<Option<T>>,
) -> anyhow::Result<T> {
    let end = Instant::now() + deadline;
    loop {
        if let Some(value) = check().await? {
            return Ok(value);
        }
        ensure!(Instant::now() < end, "{what} within {deadline:?}");
        tokio::time::sleep(interval).await;
    }
}

/// The source path of an example application.
pub fn application(package: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/apps")
        .join(package)
}

/// The path of a fixture application's source package.
pub fn fixture(package: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/fixtures")
        .join(package)
}

/// One more environment of an org. Schedules `wamn env deactivate-project` when dropped.
pub struct OtherEnv<'a> {
    org: &'a Org,
    pub triple: Triple,
    pub file: std::path::PathBuf,
    _scratch: tempfile::TempDir,
}

impl<'a> OtherEnv<'a> {
    /// Apply the org's existing fixture project in another environment.
    pub async fn apply(org: &'a Org, env: &str, app: &str) -> anyhow::Result<Self> {
        let scratch = tempfile::tempdir()?;
        let file = scratch.path().join("env.yaml");
        std::fs::write(
            &file,
            serde_json::to_vec(&env_document(&org.name, env, app, false))?,
        )?;
        let env = Self {
            org,
            triple: Triple::new(org.name.clone(), env.parse()?, PROJECT.parse()?),
            file,
            _scratch: scratch,
        };
        failure::env(&env.triple);
        org.create_env(&env.file).await?;
        let mut command = org.command().await?;
        command.args(["env", "apply", "--env"]).arg(&env.file);
        run(command).await?;
        Ok(env)
    }
}

impl Drop for OtherEnv<'_> {
    fn drop(&mut self) {
        failure::delete_env(self.org, &self.triple);
    }
}

/// Run one `wamn` child with the owner session and return its output.
pub async fn wamn(org: &Org, args: &[&str]) -> anyhow::Result<String> {
    let mut command = org.command().await?;
    command.args(args);
    run(command).await
}

/// Create an API service with the test route caller role and return its principal and token.
pub async fn caller(
    org: &Org,
    triple: &Triple,
    env_file: &Path,
    name: &str,
    display_name: &str,
    lifetime_seconds: u64,
) -> anyhow::Result<(PrincipalId, String)> {
    let scratch = tempfile::tempdir()?;
    let secret = scratch.path().join("caller.json");
    let mut command = org.command().await?;
    command
        .args(["create-api-service", "--project", triple.project.as_str()])
        .arg("--env")
        .arg(env_file)
        .args(["--name", name])
        .args(["--display-name", display_name, "--role", CALLER_ROLE])
        .args([
            "--lifetime-seconds",
            &lifetime_seconds.to_string(),
            "--emit-secret",
        ])
        .arg(&secret);
    run(command).await?;
    let mut service: Value = serde_json::from_slice(&std::fs::read(&secret)?)?;
    std::fs::remove_file(&secret)?;
    let Value::String(bearer) = service["token"].take() else {
        bail!("the API service secret has no token");
    };
    let principal = service["principal_id"]
        .as_str()
        .context("the API service secret has no principal")?
        .parse()?;
    Ok((principal, bearer))
}

/// GET a read route with one request element in its query, and return the status and body.
pub async fn read(routes: &Routes, path: &str, input: &Value) -> anyhow::Result<(u16, Value)> {
    let mut url = url::Url::parse(&format!("{}{path}", routes.endpoint))?;
    url.query_pairs_mut().extend_pairs(
        input
            .as_object()
            .context("read input")?
            .iter()
            .map(|(name, value)| (name, value.to_string())),
    );
    let response = routes
        .client
        .request(hyper::Method::GET, url.as_str())
        .header("Host", &routes.host)
        .bearer_auth(&routes.bearer)
        .send()
        .await?;
    Ok((
        response.status().as_u16(),
        serde_json::from_slice(&super::response_body(response).await?)?,
    ))
}

/// Delete the one host pod of the environment, and return its UID. `grace` of zero
/// kills it without a drain.
pub async fn delete_host(
    client: &kube::Client,
    env: &Env,
    grace: Option<u32>,
) -> anyhow::Result<String> {
    let [pod] = <[_; 1]>::try_from(host_pods(env).await?)
        .map_err(|found| anyhow::anyhow!("{} host pods, not one", found.len()))?;
    let uid = pod.metadata.uid.context("host pod UID")?;
    let name = pod.metadata.name.context("host pod name")?;
    let params = DeleteParams {
        grace_period_seconds: grace,
        ..DeleteParams::default()
    };
    Api::<Pod>::namespaced(client.clone(), &env.namespace())
        .delete(&name, &params)
        .await?;
    Ok(uid)
}

/// Wait until a host pod other than `old` is Ready, and every WorkloadDaemonSet of the
/// environment namespace runs a Ready instance on that pod.
pub async fn wait_host_restarted(
    client: &kube::Client,
    env: &Env,
    old: &str,
) -> anyhow::Result<()> {
    let pod = until(RESTART_DEADLINE, "a new host pod is Ready", || async {
        Ok(host_pods(env)
            .await?
            .into_iter()
            .find(|pod| pod.metadata.uid.as_deref() != Some(old) && ready(pod)))
    })
    .await?;
    let host = until(
        RESTART_DEADLINE,
        "the new host pod registers its Host",
        || async {
            Ok(host_object(client, &pod)
                .await?
                .and_then(|host| Some(host.data["hostId"].as_str()?.to_owned())))
        },
    )
    .await?;
    let api = |kind, plural| {
        let resource = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("runtime.wasmcloud.dev", "v1alpha1", kind),
            plural,
        );
        Api::<DynamicObject>::namespaced_with(client.clone(), &env.namespace(), &resource)
    };
    let daemon_sets = api("WorkloadDaemonSet", "workloaddaemonsets");
    let instances = api("Workload", "workloads");
    until(
        RESTART_DEADLINE,
        "every WorkloadDaemonSet runs a Ready instance on the new host",
        || async {
            let owners = daemon_sets.list(&ListParams::default()).await?.items;
            if owners.is_empty() {
                bail!("the environment namespace has no WorkloadDaemonSet");
            }
            let instances = instances.list(&ListParams::default()).await?.items;
            Ok(owners
                .iter()
                .all(|owner| {
                    instances.iter().any(|instance| {
                        instance.data["spec"]["hostId"].as_str() == Some(host.as_str())
                            && instance
                                .metadata
                                .owner_references
                                .as_deref()
                                .unwrap_or_default()
                                .iter()
                                .any(|reference| {
                                    Some(&reference.uid) == owner.metadata.uid.as_ref()
                                })
                            && instance.data["status"]["conditions"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .any(|condition| {
                                    condition["type"] == "Ready" && condition["status"] == "True"
                                })
                    })
                })
                .then_some(()))
        },
    )
    .await
}
