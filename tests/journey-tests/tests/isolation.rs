//! Network isolation between environments in one org and across org namespaces.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::host::{FIXTURE, fixture, ready, ready_host_pod};
use common::request::{self, OtherEnv, until};
use common::{
    App, Cluster, Org, PROBE, active_project_database, exec, identity_pods, identity_port,
    probe_image, probe_template, run_job,
};
use k8s_openapi::api::core::v1::{Pod, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::Api;
use kube::api::{AttachParams, ListParams};
use serde_json::json;
use tokio::time::timeout;
use wamn_env::app_chart::plan::workload_name;
use wamn_http_client::HttpClient;
use wamn_registry::configuration::HOST_HTTP_PORT;
use wamn_registry::{Triple, name, resource_names};

const OBSERVE_DEADLINE: Duration = Duration::from_mins(5);
const JOB_DEADLINE: Duration = Duration::from_mins(2);
const HOST_NAME_LABEL: &str = "wasmcloud.com/name";
const HOST_PROBES: u16 = 8081;
const POSTGRES: u16 = 5432;
const APP_HTTP: u16 = 80;

common::journey! {
    async fn envs_in_one_org_are_isolated() -> anyhow::Result<()> {
        let b = App::prepare(&fixture(), FIXTURE)
            .await
            .context("deploy the application in B")?;
        let org = &b.env.org;
        let a = OtherEnv::apply(org, "alpha", FIXTURE)
            .await
            .context("apply environment A in the shared org")?;
        check_isolation(&org.cluster, &a.triple, &b).await
    }
}

common::journey! {
    async fn host_cannot_reach_identity_password_port() -> anyhow::Result<()> {
        let env = Org::create().await?.apply(FIXTURE).await?;
        let org = &env.org;
        let cluster = &org.cluster;
        let client = &cluster.client;
        let host = ready_host_pod(&env, OBSERVE_DEADLINE).await?;
        let host_name = host.metadata.name.context("host pod name")?;
        let hosts = Api::namespaced(client.clone(), &env.namespace());
        let (_, pods) = identity_pods(client).await?;
        let identity = pods.into_iter().find(ready).context("ready identity pod")?;
        let password = SocketAddr::new(pod_ip(&identity)?, identity_port(&identity, "password")?);

        let web_host = format!("{}.{}", org.name, cluster.outputs.base_domain);
        let reply = HttpClient::builder(Duration::from_secs(10))
            .build()?
            .post(format!("http://{}/password/recover", cluster.outputs.web_address))
            .header("host", &web_host)
            .header("origin", format!("https://{web_host}"))
            .header("sec-fetch-site", "same-origin")
            .json(&json!({}))
            .send()
            .await?;
        ensure!(reply.status() == hyper::StatusCode::BAD_REQUEST,
            "the web proxy did not reach identity's password route: {}", reply.status());

        let result = exec(&hosts, &host_name, &AttachParams::default(), [
            "bash", "-c", PROBE, "probe", &password.ip().to_string(), &password.port().to_string(),
        ]).await?;
        let result = probe_result(result.lines().next(), password)?;
        ensure!(matches!(result, "timeout" | "refused"),
            "host probe of identity's password listener at {password}: {result}");

        Ok(())
    }
}

common::journey! {
    async fn envs_in_two_orgs_are_isolated() -> anyhow::Result<()> {
        let b = App::prepare(&fixture(), FIXTURE)
            .await
            .context("deploy the application in B")?;
        let a = Org::create().await?.apply(FIXTURE).await?;
        check_isolation(&a.org.cluster, &a.triple, &b).await
    }
}

async fn check_isolation(cluster: &Cluster, a: &Triple, b: &App) -> anyhow::Result<()> {
    let namespace = &name::env_key(&a.org, &a.env);
    let client = &cluster.client;
    let (labels, image, control, targets) = timeout(OBSERVE_DEADLINE, async {
        let labels = source_labels(client, a).await?;
        let database = active_project_database(cluster, a).await?;
        let project = name::project_cluster(&database);
        let image = probe_image(client, namespace, &project).await?;
        let rw = primary_service_name(&database, namespace)?;
        let control = service_address(client, namespace, &rw, POSTGRES).await?;
        let targets = live_targets(b).await?;
        anyhow::Ok((labels, image, control, targets))
    })
    .await
    .with_context(|| {
        format!("observe the probe source {a} and its targets within {OBSERVE_DEADLINE:?}")
    })??;

    let addresses = std::iter::once(control).chain(targets.iter().map(|(_, address)| *address));
    let template = probe_template(image, labels, addresses);
    let (exit, logs) = run_job(client, namespace, template, JOB_DEADLINE).await?;
    ensure!(exit == 0, "{a} probe exited {exit}: {logs}");
    let mut results = logs.lines();
    let control_result = probe_result(results.next(), control)
        .with_context(|| format!("setup: {a} has no valid result for its database at {control}"))?;
    ensure!(
        control_result == "connected",
        "setup: {a} could not connect to its database at {control}: {control_result}"
    );
    for (target, address) in targets {
        let result = probe_result(results.next(), address)?;
        ensure!(
            matches!(result, "timeout" | "refused"),
            "{a} must be refused by B's {target} at {address}: {result}"
        );
    }
    ensure!(
        results.next().is_none(),
        "{a} probe emitted extra results: {logs}"
    );
    Ok(())
}

fn probe_result(line: Option<&str>, address: SocketAddr) -> anyhow::Result<&str> {
    let prefix = format!("{} {} ", address.ip(), address.port());
    line.and_then(|line| line.strip_prefix(&prefix))
        .with_context(|| format!("expected a probe result for {address}, got {line:?}"))
}

// OtherEnvironment exposes a coordinate, so look up its pod by the host group label.
async fn source_labels(
    client: &kube::Client,
    a: &Triple,
) -> anyhow::Result<BTreeMap<String, String>> {
    let group = name::env_host_name(&a.org, &a.env);
    let host_selector = name::host_selector(&group);
    let selector = ListParams::default().labels(&host_selector);
    let (group_label, _) = host_selector
        .split_once('=')
        .context("host group selector")?;
    let pods = Api::<Pod>::namespaced(client.clone(), &name::env_key(&a.org, &a.env));
    let pod = until(
        OBSERVE_DEADLINE,
        &format!("{a} has a Ready host pod"),
        || async { Ok(pods.list(&selector).await?.items.into_iter().find(ready)) },
    )
    .await?;
    let mut labels = pod.metadata.labels.context("A's host pod has no labels")?;
    [HOST_NAME_LABEL, group_label]
        .into_iter()
        .map(|key| {
            labels
                .remove_entry(key)
                .with_context(|| format!("{a} host pod lacks {key}"))
        })
        .collect()
}

async fn live_targets(b: &App) -> anyhow::Result<[(&'static str, SocketAddr); 5]> {
    let env = &b.env;
    let triple = &env.triple;
    let cluster = &env.org.cluster;
    let client = &cluster.client;
    let namespace = &env.namespace();
    let host = ready_host_pod(env, OBSERVE_DEADLINE).await?;
    let host_ip = pod_ip(&host)?;
    // The Ready condition proves the probe listener, and the web call proves HTTP.
    ensure!(
        host.spec
            .iter()
            .flat_map(|spec| &spec.containers)
            .any(|container| {
                let Some(probe) = container
                    .readiness_probe
                    .as_ref()
                    .and_then(|probe| probe.http_get.as_ref())
                else {
                    return false;
                };
                match &probe.port {
                    IntOrString::Int(port) => *port == i32::from(HOST_PROBES),
                    IntOrString::String(name) => container.ports.iter().flatten().any(|port| {
                        port.name.as_ref() == Some(name)
                            && port.container_port == i32::from(HOST_PROBES)
                    }),
                }
            }),
        "{triple} host lacks an HTTP readiness probe on {HOST_PROBES}"
    );

    let database = active_project_database(cluster, triple).await?;
    let project = name::project_cluster(&database);
    let rw = primary_service_name(&database, namespace)?;
    let primary_selector = format!("cnpg.io/cluster={project},cnpg.io/instanceRole=primary");
    let primary = Api::<Pod>::namespaced(client.clone(), namespace)
        .list(&ListParams::default().labels(&primary_selector))
        .await?
        .items
        .into_iter()
        .find(ready)
        .with_context(|| format!("{project} has no Ready primary pod"))?;
    let primary_ip = pod_ip(&primary)?;
    let release = resource_names::app_release_name(
        &triple.org,
        &triple.project,
        &triple.env,
        &FIXTURE.parse()?,
    );
    let http = workload_name(&release);
    let host_http = SocketAddr::new(host_ip, HOST_HTTP_PORT);
    let primary_postgres = SocketAddr::new(primary_ip, POSTGRES);
    let (rw_address, http_address) = tokio::try_join!(
        ready_service(client, namespace, &rw, POSTGRES, primary_postgres),
        ready_service(client, namespace, &http, APP_HTTP, host_http),
    )?;
    let hosts = Api::namespaced(client.clone(), namespace);
    let host_name = host.metadata.name.context("B's host pod name")?;
    let primary_result = exec(
        &hosts,
        &host_name,
        &AttachParams::default(),
        [
            "bash",
            "-c",
            PROBE,
            "probe",
            &primary_ip.to_string(),
            &POSTGRES.to_string(),
        ],
    )
    .await
    .with_context(|| format!("probe {project}'s primary from B's host"))?;
    let result = probe_result(Some(primary_result.trim_end()), primary_postgres)?;
    ensure!(
        result == "connected",
        "B's host could not connect to its primary at {primary_postgres}: {result}"
    );

    // The Service endpoint above identifies the host that must serve this request.
    let (status, answer) = request::read(&b.routes, "/widget/list", &json!({"selector": {}}))
        .await
        .context("read B's fixture through the web edge")?;
    ensure!(
        status == 200 && answer[0]["value"]["rows"].is_array(),
        "{triple} fixture answered {status}: {answer}"
    );

    Ok([
        ("host HTTP", host_http),
        ("host probes", SocketAddr::new(host_ip, HOST_PROBES)),
        ("PostgreSQL Service", rw_address),
        ("PostgreSQL primary", primary_postgres),
        ("application Service", http_address),
    ])
}

fn pod_ip(pod: &Pod) -> anyhow::Result<IpAddr> {
    let address = pod
        .status
        .as_ref()
        .and_then(|status| status.pod_ip.as_deref())
        .with_context(|| format!("pod {:?} has no IP", pod.metadata.name))?;
    address
        .parse()
        .with_context(|| format!("invalid pod IP {address}"))
}

fn primary_service_name(database: &str, namespace: &str) -> anyhow::Result<String> {
    let mut host = name::project_database_host(database, namespace);
    host.truncate(host.find('.').context("project database service domain")?);
    Ok(host)
}

async fn service_address(
    client: &kube::Client,
    namespace: &str,
    name: &str,
    port: u16,
) -> anyhow::Result<SocketAddr> {
    let spec = Api::<Service>::namespaced(client.clone(), namespace)
        .get(name)
        .await
        .with_context(|| format!("read Service {namespace}/{name}"))?
        .spec
        .with_context(|| format!("Service {namespace}/{name} has no spec"))?;
    ensure!(
        spec.ports
            .iter()
            .flatten()
            .any(|entry| entry.port == i32::from(port)),
        "Service {namespace}/{name} has no port {port}"
    );
    let ip = spec
        .cluster_ip
        .and_then(|ip| ip.parse().ok())
        .with_context(|| format!("Service {namespace}/{name} has no ClusterIP"))?;
    Ok(SocketAddr::new(ip, port))
}

async fn ready_service(
    client: &kube::Client,
    namespace: &str,
    name: &str,
    port: u16,
    backend: SocketAddr,
) -> anyhow::Result<SocketAddr> {
    let address = service_address(client, namespace, name, port).await?;
    let slices = Api::<EndpointSlice>::namespaced(client.clone(), namespace);
    let selector = ListParams::default().labels(&format!("kubernetes.io/service-name={name}"));
    let ip = backend.ip().to_string();
    until(
        OBSERVE_DEADLINE,
        &format!("Service {namespace}/{name} has Ready endpoint {backend}"),
        || async {
            let ready_addresses = slices
                .list(&selector)
                .await?
                .items
                .into_iter()
                .filter(|slice| {
                    slice
                        .ports
                        .iter()
                        .flatten()
                        .any(|port| port.port == Some(i32::from(backend.port())))
                })
                .flat_map(|slice| slice.endpoints)
                .filter(|endpoint| {
                    endpoint
                        .conditions
                        .as_ref()
                        .and_then(|conditions| conditions.ready)
                        != Some(false)
                })
                .flat_map(|endpoint| endpoint.addresses)
                .collect::<BTreeSet<_>>();
            // These Services must serve through the exact pod probed below.
            Ok((ready_addresses.len() == 1 && ready_addresses.contains(&ip)).then_some(address))
        },
    )
    .await
}
