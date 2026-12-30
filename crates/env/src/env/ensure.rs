//! Explicit environment provisioning, shared credentials, and CDC resources.
//! Application activation reads these resources without creating or reconciling them.

use crate::env_sql_effects;
use crate::platform_env::HostCapacity;
use crate::registry::lifecycle_lock::LifecycleLock;
use anyhow::Context as _;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use wamn_postgres::database::ConnectionConfig;
use wamn_registry::{EnvName, OrgId, Triple, name};

use super::Platform;

/// Remove one project's runtime access and wait until its credentials are unmounted.
pub(super) async fn suspend_project(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
    drain_bound_seconds: Option<i32>,
) -> anyhow::Result<()> {
    let values = read_host_values(
        platform,
        system,
        &triple.org,
        &triple.env,
        &[triple.project.as_str()],
        drain_bound_seconds,
    )
    .await?;
    super::release::upgrade_host(platform, &triple.org, &triple.env, &values).await?;
    wait_for_unmount(platform, system, triple).await
}

pub(super) async fn wait_for_unmount(
    platform: &Platform,
    system: &LifecycleLock,
    triple: &Triple,
) -> anyhow::Result<()> {
    let connection = env_sql_effects::connection(system, triple).await?;
    wait_for_database_unmount(platform, triple, &connection.database).await
}

pub(super) async fn wait_for_database_unmount(
    platform: &Platform,
    triple: &Triple,
    database: &str,
) -> anyhow::Result<()> {
    let name = name::env_host_name(&triple.org, &triple.env);
    let login = name::project_login_certificate(database, wamn_role::PLATFORM_LOGIN);
    wait_for_hosts(platform, &name, |pod| {
        pod["spec"]["volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|volume| {
                volume["name"] == "project-database"
                    && volume["projected"]["sources"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|source| source["secret"]["name"] == login)
            })
    })
    .await
}

pub(super) async fn wait_for_hosts(
    platform: &Platform,
    name: &str,
    remaining: impl Fn(&Value) -> bool,
) -> anyhow::Result<()> {
    use std::time::Duration;
    use tokio::time::{Instant, sleep_until, timeout_at};

    let started = Instant::now();
    let mut deadline = started + Duration::from_secs(120);
    let mut next_check = started;
    loop {
        let pods = timeout_at(deadline, async {
            sleep_until(next_check).await;
            platform.cluster.host_pods(name).await
        })
        .await
        .context("host pods are still present")??;
        let grace = pods["items"]
            .as_array()
            .context("host pod list has no items")?
            .iter()
            .filter(|pod| {
                !wamn_kubernetes::deployment_components::pod_finished(
                    pod["status"]["phase"].as_str(),
                ) && remaining(pod)
            })
            .map(|pod| {
                pod["spec"]["terminationGracePeriodSeconds"]
                    .as_u64()
                    .unwrap_or(0)
            })
            .max();
        let Some(grace) = grace else {
            return Ok(());
        };
        // Allow time for the pod list to reflect shutdown.
        deadline = deadline.max(started + Duration::from_secs(grace.saturating_add(15)));
        next_check = Instant::now() + Duration::from_secs(2);
    }
}

pub(super) async fn read_host_values(
    platform: &Platform,
    system: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    excluded: &[&str],
    drain_bound_seconds: Option<i32>,
) -> anyhow::Result<Value> {
    let (projects, drain_bound_seconds) =
        read_host_projects(system, org, env, excluded, drain_bound_seconds).await?;
    let capacity = env_sql_effects::host_capacity(system, org, env).await?;
    let stop = !env_sql_effects::env_active(system, org, env).await?;
    render_host_values(
        platform,
        org,
        env,
        &projects,
        drain_bound_seconds,
        capacity,
        stop,
    )
    .await
}

pub(super) async fn read_host_projects(
    system: &LifecycleLock,
    org: &OrgId,
    env: &EnvName,
    excluded: &[&str],
    drain_bound_seconds: Option<i32>,
) -> anyhow::Result<(Map<String, Value>, i32)> {
    let (projects, drain_bound_seconds) =
        env_sql_effects::host_projects(system, org, env, excluded, drain_bound_seconds).await?;
    let mut eligible = Map::new();
    for project in projects {
        let triple = Triple::new(org.clone(), env.clone(), project);
        let connection = env_sql_effects::connection(system, &triple).await?;
        eligible.insert(
            triple.project.to_string(),
            host_project_values(&triple, &connection)?,
        );
    }
    Ok((eligible, drain_bound_seconds))
}

pub(super) fn empty_host_values(
    org: &OrgId,
    env: &EnvName,
    projects: &Map<String, Value>,
) -> Option<Value> {
    projects.is_empty().then(|| json!({"org":org, "env":env}))
}

pub(super) async fn render_host_values(
    platform: &Platform,
    org: &OrgId,
    env: &EnvName,
    projects: &Map<String, Value>,
    drain_bound_seconds: i32,
    capacity: HostCapacity,
    stop: bool,
) -> anyhow::Result<Value> {
    if let Some(values) = empty_host_values(org, env, projects) {
        return Ok(values);
    }

    let image = platform
        .selected_chart
        .as_ref()
        .context("release chart is not selected")?
        .image("host")?;

    let workflow = if stop {
        String::new()
    } else {
        super::broker::workflow_inbox(platform, org, env).await?
    };
    let mut values = host_values(
        org,
        env,
        &platform.cluster.namespace,
        image,
        drain_bound_seconds,
        capacity,
        projects,
        &platform.nats_url,
        &platform.identity_issuer,
        platform.workload_network.host_http_port,
        platform.packages.registry_token_metadata,
        platform.packages.insecure_registry,
        &platform.packages.oci_ca_paths,
        &serde_json::to_value(&platform.oauth_encryption)?,
        &workflow,
        &platform.host_tracing,
        platform.object_store.as_ref(),
        platform.node_roles,
        platform.host_core_instances,
        platform.host_capture_throttle.as_ref(),
    );
    if stop {
        values["placement"]["replicas"] = 0.into();
    }
    Ok(values)
}

/// Build the host chart values for one project's connection and workload logins.
pub fn host_project_values(
    triple: &Triple,
    connection: &ConnectionConfig,
) -> anyhow::Result<Value> {
    let (org, project, env) = (&triple.org, &triple.project, &triple.env);
    anyhow::ensure!(
        connection.credentials.namespace == connection.server_ca.namespace,
        "project login Secrets and server CA must share an environment namespace"
    );
    let mut logins = Map::new();
    for (family, config) in crate::provision_project_env::workload::connections(connection)? {
        let role = match family {
            wamn_identity_protocol::workload_role::WorkloadRoleFamily::App => "guest-sql",
            wamn_identity_protocol::workload_role::WorkloadRoleFamily::Platform => "platform",
            wamn_identity_protocol::workload_role::WorkloadRoleFamily::Migration => continue,
        };
        logins.insert(role.into(), config.credentials.name.into());
    }
    Ok(json!({
        "host":connection.host,
        "port":connection.port,
        "database":connection.database,
        "cluster":name::project_cluster(&connection.database),
        "logins":logins,
        "stream":name::workflow_streams(org, project, env),
    }))
}

/// Build the environment host chart values from resolved deployment inputs.
#[expect(clippy::too_many_arguments, reason = "resolved inputs for one chart")]
pub fn host_values(
    org: &OrgId,
    env: &EnvName,
    namespace: &str,
    image: &str,
    drain_bound_seconds: i32,
    capacity: HostCapacity,
    projects: &Map<String, Value>,
    nats_url: &str,
    identity_issuer: &str,
    host_http_port: std::num::NonZeroU16,
    registry_token_metadata: bool,
    insecure_registry: bool,
    oci_ca_paths: &[PathBuf],
    oauth_encryption: &Value,
    workflow_inbox: &str,
    tracing: &wamn_platform_install::org::TraceSettings,
    object_store: Option<&Value>,
    node_roles: bool,
    core_instances: Option<std::num::NonZeroU32>,
    capture_throttle: Option<&Value>,
) -> Value {
    let mut values = json!({
        "org":org,
        "env":env,
        "namespace":namespace,
        "hostName":name::env_host_name(org, env),
        "serviceAccount":name::env_service_account(org, env),
        "image":image,
        "drainBoundSeconds":drain_bound_seconds,
        "guestPoolSize":capacity.guest_pool_size,
        "captureThrottle":capture_throttle,
        "placement":{"replicas":capacity.host_pods},
        "projects":projects,
        "natsUrl":nats_url,
        "identityIssuer":identity_issuer,
        "workloadNetwork":{"hostHttpPort":host_http_port},
        "registryTokenMetadata":registry_token_metadata,
        "insecureRegistry":insecure_registry,
        "ociCaPaths":oci_ca_paths,
        "oauthEncryption":oauth_encryption,
        "oauthSecret":wamn_platform_install::provision_org::OAUTH_SECRET,
        "traceEndpoint":tracing.endpoint,
        "traceSampler":tracing.sampler,
        "traceSamplingRatio":tracing.sampling_ratio,
        "envNats":{
            "data":name::env_nats_secret(org,env,"data"),
            "native":name::env_nats_secret(org,env,"workflow-native"),
            "workflow":{"secret":name::env_nats_secret(org,env,"workflow"), "inbox":workflow_inbox},
            "subjects":format!("{},{}", name::env_event_subjects(org, env), name::env_topic_subjects(org, env)),
        },
    });
    if let Some(object_store) = object_store.filter(|store| store.get("origin").is_some()) {
        values["objectStore"].clone_from(object_store);
    }
    if node_roles {
        crate::node_role::place(&mut values["placement"], crate::node_role::NodeRole::Host);
    }
    if let Some(core_instances) = core_instances {
        values["coreInstances"] = core_instances.get().into();
    }
    values
}

/// Provision the project event streams through its environment account.
pub(super) async fn ensure_stream(
    platform: &Platform,
    triple: &Triple,
    retention: super::document::EventRetention,
) -> anyhow::Result<()> {
    let broker = super::broker::job_user(
        platform,
        &triple.org,
        &triple.env,
        wamn_identity_protocol::nats::UserPurpose::StreamAdmin,
    )
    .await?;
    wamn_broker::deployment::provision(
        &platform.nats_url,
        &broker,
        triple,
        platform.nats_members,
        retention.data_change.age(),
        retention.topic.age(),
    )
    .await
}
