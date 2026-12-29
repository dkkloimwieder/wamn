//! The `host` subcommand: a ClusterHost deployable by the runtime-operator
//! Helm chart. Arg surface mirrors what the chart's runtime deployment
//! template renders for `wash host` (charts/runtime-operator).

use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant as StdInstant};

use anyhow::Context as _;
use clap::Args;
use clap::builder::TypedValueParser as _;
use tokio::time::Instant;
use wash_runtime::engine::WasmProposal;
use wash_runtime::engine::guest_memory::GuestMemoryMode;
use wash_runtime::engine::host_memory::HostMemoryBudgets;
use wash_runtime::host::HostConfig;
use wash_runtime::host::http::{HostHandler as _, Ingress, TlsConfig};
use wash_runtime::host::probes::{self, Liveness, ProbeState};
use wash_runtime::observability::{MeterKind, Meters};
use wash_runtime::plugin;
use wash_runtime::sockets::policy::EgressMode;
use wash_runtime::washlet::AttachedHostControl;

mod app_route;
mod commands;
mod files;
mod host_route;
mod platform_http;
mod updates;
mod workflow;

use wamn_authentication::authorization::Authorization;
use wamn_authentication::route_authentication::PlatformRouteAuthenticator;
use wamn_engine::engine::{
    DEFAULT_CORE_INSTANCES, MEMORY_CAP_BYTES, build_engine_with_host_memory,
};
use wamn_engine::expected_router::{ExpectedHostRouter, expected_host_router};
use wamn_engine::ingress::IngressRouting;
use wamn_identity_client::nats::host_user_credentials;
use wamn_plugin::{HELD_BYTES, OperationHost, TopicSender};
use wamn_postgres::WamnPostgres;
use wamn_registry::configuration::HOST_HTTP_PORT;
use wamn_registry::name::{PROJECT_HOST_LABEL_VALUE, project_host_label};

#[derive(Debug, Args)]
pub struct HostArgs {
    /// The host group label to assign to the host
    #[arg(long = "host-group", default_value = "default")]
    pub host_group: String,

    /// NATS URL for control-plane communications
    #[arg(long = "scheduler-nats-url")]
    pub scheduler_nats_url: String,

    /// Keep serving HTTP after readiness ends so traffic removal can propagate.
    #[arg(long, default_value = "5s", value_parser = humantime::parse_duration)]
    pub drain_delay: Duration,

    #[arg(long = "scheduler-nats-tls-ca")]
    pub scheduler_nats_tls_ca: Option<PathBuf>,

    /// NATS URL for the `wasmcloud:nats` default binding and the workflow broker.
    #[arg(long = "data-nats-url")]
    pub data_nats_url: String,

    #[arg(long = "data-nats-tls-ca")]
    pub data_nats_tls_ca: Option<PathBuf>,

    #[arg(long = "data-nats-creds")]
    pub data_nats_creds: Option<PathBuf>,

    /// The host configuration file that the operator chart renders for the
    /// host group's `plugins` entries.
    #[arg(long, default_value = "/etc/wasmcloud/host-config/config.yaml")]
    pub user_config: PathBuf,

    /// The pod namespace supplied by the runtime operator.
    #[arg(long)]
    pub environment: Option<String>,

    /// Installation settings supplied by the environment chart.
    #[arg(long)]
    pub settings: PathBuf,

    /// The host name to assign to the host (chart passes the pod IP)
    #[arg(long = "host-name")]
    pub host_name: Option<String>,

    /// Address for the workload HTTP server
    #[arg(long, default_value_t = SocketAddr::from((Ipv4Addr::UNSPECIFIED, HOST_HTTP_PORT)))]
    pub http_addr: SocketAddr,

    /// Address for native readiness and liveness probes.
    #[arg(long, default_value = "0.0.0.0:8081")]
    pub probe_addr: Option<SocketAddr>,

    /// Maximum simultaneous incoming HTTP connections.
    #[arg(long, env = "WASH_MAX_HTTP_INGRESS_CONNECTIONS")]
    pub max_http_ingress_connections: Option<usize>,

    /// Maximum workloads that the native host starts concurrently.
    #[arg(long, env = "WASH_MAX_CONCURRENT_STARTS", default_value = "4")]
    pub max_concurrent_starts: Option<usize>,

    #[arg(long = "tls-cert-path", requires = "tls_key_path")]
    pub tls_cert_path: Option<PathBuf>,

    #[arg(long = "tls-key-path", requires = "tls_cert_path")]
    pub tls_key_path: Option<PathBuf>,

    /// Extra PEM CA bundles trusted when pulling from OCI registries: for a
    /// registry behind a private or in-cluster CA, which the compiled-in public
    /// roots do not cover. Applies to every pull this host makes — the
    /// ClusterHost's workload components and this process's digest-verified
    /// component source alike.
    ///
    /// Prefer this to `--allow-insecure-registries`, which does not relax
    /// verification but replaces it: that flag switches every registry to plain
    /// HTTP, so credentials travel in the clear and no certificate is validated.
    ///
    /// Named to match what the chart renders (`hostGroups[].ociCaPaths` →
    /// `--oci-ca-path`, charts/runtime-operator/templates/runtime/deployment.yaml).
    #[arg(long = "oci-ca-path", value_name = "PATH")]
    oci_ca_paths: Vec<PathBuf>,

    /// The directory to use for caching OCI artifacts
    #[arg(long = "oci-cache-dir", default_value = "/oci-cache")]
    pub oci_cache_dir: Option<PathBuf>,

    /// Extra wasm proposals to enable on the engine (comma-separated)
    #[arg(long = "wasm-proposal", value_delimiter = ',')]
    pub wasm_proposals: Vec<WasmProposal>,

    /// Total guest-memory budget, applied according to guest-memory-mode.
    /// The separate process memory limit remains enforced in either mode.
    #[arg(long = "max-guest-memory", env = "WASH_HOST_MAX_GUEST_MEMORY")]
    pub max_guest_memory: Option<String>,

    /// Largest linear memory a guest can allocate.
    #[arg(
        long = "default-heap-memory",
        env = "WASH_DEFAULT_HEAP_MEMORY",
        default_value_t = MEMORY_CAP_BYTES.to_string()
    )]
    pub default_heap_memory: String,

    /// Core instances that Wasmtime's pooling allocator reserves.
    #[arg(
        long = "core-instances",
        env = "WASH_CORE_INSTANCES",
        default_value_t = DEFAULT_CORE_INSTANCES
    )]
    pub core_instances: u32,

    /// Guest memory mode. Enforce refuses growth beyond the container-derived guest budget.
    #[arg(
        long,
        env = "WASH_GUEST_MEMORY_MODE",
        default_value = "enforce",
        value_parser = clap::builder::PossibleValuesParser::new(["count", "enforce"])
            .map(|mode| if mode == "enforce" { GuestMemoryMode::Enforce } else { GuestMemoryMode::Count })
    )]
    pub guest_memory_mode: GuestMemoryMode,

    /// Raw-socket egress mode. Enforce blocks traffic refused by policy.
    /// The chart renders this flag from `networking.socketEgress`.
    #[arg(
        long,
        default_value = "enforce",
        value_parser = clap::builder::PossibleValuesParser::new(["count", "enforce"])
            .map(|mode| if mode == "enforce" { EgressMode::Enforce } else { EgressMode::Count })
    )]
    pub socket_egress: EgressMode,
}

const OAUTH_KEY: &str = "/etc/wamn/oauth/key";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    org: wamn_registry::OrgId,
    env: wamn_registry::EnvName,
    namespace: String,
    drain_bound_seconds: u64,
    #[serde(default = "wamn_postgres::default_guest_pool_size")]
    guest_pool_size: i32,
    #[serde(default)]
    capture_throttle: wamn_plugin::capture::Settings,
    identity_issuer: Option<String>,
    identity_ca: PathBuf,
    insecure_registry: bool,
    object_store_origin: Option<String>,
    oauth_encryption: Option<wamn_envelope::encryption::Configuration>,
    database_credential_root: PathBuf,
    projects: BTreeMap<wamn_registry::ProjectId, wamn_postgres::HostProject>,
}

fn project_labels(
    projects: &BTreeMap<wamn_registry::ProjectId, wamn_postgres::HostProject>,
) -> impl Iterator<Item = (String, &'static str)> {
    projects
        .keys()
        .map(|project| (project_host_label(project), PROJECT_HOST_LABEL_VALUE))
}

/// Native plugin declarations and mounted Secret catalogs from the host chart.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UserConfig {
    host: UserHost,
    #[serde(default)]
    secrets: std::collections::BTreeMap<String, UserSecret>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UserSecret {
    dir: PathBuf,
}

#[derive(serde::Deserialize)]
struct UserHost {
    #[serde(default)]
    plugins: Vec<UserPlugin>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UserPlugin {
    id: String,
    #[serde(default)]
    config: HashMap<String, String>,
    #[serde(default)]
    bindings: std::collections::BTreeMap<String, UserBinding>,
    #[serde(default)]
    workload_config: Option<String>,
    #[serde(default)]
    secret_from: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UserBinding {
    #[serde(default)]
    config: HashMap<String, String>,
}

const HOST_PLUGIN_SECRET_DIRECTORY: &str = "/etc/wasmcloud/host-plugin-secrets";

/// The operator's binding declarations from the chart's host configuration
/// file. A `wasmcloud:nats` binding that names no `servers` dials the data
/// connection with its credentials, as `wash host` does. A binding with its own
/// server uses its own credential and TLS settings.
fn plugin_bindings(args: &HostArgs, source: &str) -> anyhow::Result<plugin::PluginBindings> {
    let config: UserConfig = serde_saphyr::from_str_with_options(
        source,
        serde_saphyr::options! {
            with_snippet: false,
            null_as_string: true,
            merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary,
        },
    )
    .map_err(|error| {
        error.location().map_or_else(
            || anyhow::anyhow!("decode the host configuration file"),
            |location| {
                anyhow::anyhow!(
                    "decode the host configuration file at line {}, column {}",
                    location.line(),
                    location.column()
                )
            },
        )
    })?;
    for entry in &config.host.plugins {
        for secret in &entry.secret_from {
            let source = config
                .secrets
                .get(secret)
                .context("plugin Secret is absent from host secrets catalog")?;
            anyhow::ensure!(
                (entry.id == wamn_plugin::WAMN_POSTGRES_ID
                    || entry.id == plugin::wasmcloud_nats::PLUGIN_NATS_ID)
                    && source.dir == PathBuf::from(HOST_PLUGIN_SECRET_DIRECTORY).join(secret),
                "unsupported plugin Secret projection"
            );
        }
    }
    let mut bindings = plugin::PluginBindings::new();
    for entry in config.host.plugins {
        let policy = match entry.workload_config.as_deref() {
            None | Some("deny") => plugin::WorkloadConfigPolicy::Deny,
            Some("allow") => plugin::WorkloadConfigPolicy::Allow,
            Some("warn") => plugin::WorkloadConfigPolicy::Warn,
            Some(_) => anyhow::bail!("invalid plugin workloadConfig"),
        };
        let mut set = plugin::PluginBindingSet::new(entry.id.clone())
            .with_base(entry.config.into())
            .with_workload_config(policy);
        for (name, binding) in entry.bindings {
            set = set.with_binding(name, binding.config.into());
        }
        if entry.id == plugin::wasmcloud_nats::PLUGIN_NATS_ID {
            let mut bundle = vec![("servers", args.data_nats_url.clone())];
            if let Some(ca) = &args.data_nats_tls_ca {
                bundle.push(("tls-ca", ca.display().to_string()));
            }
            if let Some(creds) = &args.data_nats_creds {
                let document = zeroize::Zeroizing::new(
                    std::fs::read_to_string(creds).context("read data NATS credentials")?,
                );
                bundle.push((
                    "inbox-prefix",
                    wamn_broker::nats::credentials_inbox(&document)?,
                ));
                bundle.push(("creds", creds.display().to_string()));
            }
            set = set.with_default_bundle("servers", bundle);
        }
        bindings = bindings.with_plugin(set);
    }
    Ok(bindings)
}

/// Resolve the native wash-runtime memory settings carried by the host CLI.
fn host_memory(args: &HostArgs) -> anyhow::Result<HostMemoryBudgets> {
    for (name, value) in [
        ("max-guest-memory", args.max_guest_memory.as_deref()),
        (
            "default-heap-memory",
            Some(args.default_heap_memory.as_str()),
        ),
    ] {
        anyhow::ensure!(
            value.is_none_or(|value| !value.trim().is_empty()),
            "--{name} must not be blank"
        );
    }
    HostMemoryBudgets::resolve_strs(
        args.max_guest_memory.as_deref(),
        Some(&args.default_heap_memory),
        None,
        Some(args.core_instances),
    )
    .map_err(anyhow::Error::msg)
}

/// The tracing target of the scheduler client's events. The target and the
/// `client` field distinguish these events from `wasmcloud:nats` events.
const SCHEDULER_NATS_TARGET: &str = "wamn_host::scheduler_nats";

/// The commands the scheduler client buffers while it is disconnected; a full
/// buffer makes the caller wait. The async-nats 0.49 default, stated.
const SCHEDULER_NATS_BUFFER: usize = 2048;

/// Connect the scheduler client with the given name. The client retries
/// indefinitely and buffers at most
/// `SCHEDULER_NATS_BUFFER` commands while disconnected. The first connect is
/// one attempt. Only a server that is not reachable yet (an IO, timeout or DNS
/// error) hands the first connect to the client's own retry, so the host
/// starts while NATS is down; a refused credential or TLS setup fails startup,
/// because no probe would show a host that never connects. A `ClientError`
/// event carries only the error type, so each line also counts the failed
/// passes since the last connect; async-nats logs the cause of each attempt on
/// `async_nats::connector` at debug.
async fn connect_scheduler_nats(
    args: &HostArgs,
    name: &str,
    issuer: &str,
    identity_ca: &Path,
) -> anyhow::Result<async_nats::Client> {
    let (signed, key) = host_user_credentials(issuer, identity_ca).await?;
    let mut opts = async_nats::ConnectOptions::new()
        .name(name)
        .jwt(signed.jwt, move |nonce| {
            std::future::ready(key.sign(&nonce).map_err(async_nats::AuthError::new))
        })
        .custom_inbox_prefix(signed.inbox_prefix)
        .ignore_discovered_servers()
        .max_reconnects(None)
        .client_capacity(SCHEDULER_NATS_BUFFER);
    opts = wamn_broker::nats::tls_options(opts, args.scheduler_nats_tls_ca.as_deref());
    let client = name.to_owned();
    let state = Arc::new(std::sync::Mutex::new((None::<StdInstant>, 0_u64)));
    opts = opts.event_callback(move |event| {
        let client = client.clone();
        let state = Arc::clone(&state);
        async move {
            match event {
                async_nats::Event::SlowConsumer(sid) => tracing::warn!(
                    target: SCHEDULER_NATS_TARGET,
                    %client,
                    subscription = sid,
                    "NATS slow consumer: the subscription buffer overflowed and messages were dropped"
                ),
                async_nats::Event::Disconnected => tracing::warn!(
                    target: SCHEDULER_NATS_TARGET,
                    %client,
                    "disconnected from scheduler NATS; buffered operations will be retried"
                ),
                async_nats::Event::Connected => {
                    *state.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                        (Some(StdInstant::now()), 0);
                    tracing::info!(target: SCHEDULER_NATS_TARGET, %client, "connected to scheduler NATS");
                }
                async_nats::Event::ClientError(err) => {
                    let (connected, failed_passes) = {
                        let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.1 += 1;
                        *state
                    };
                    tracing::warn!(
                        target: SCHEDULER_NATS_TARGET,
                        %client,
                        %err,
                        failed_passes,
                        since_connected = ?connected.map(|at| at.elapsed()),
                        "scheduler NATS client error"
                    );
                }
                async_nats::Event::ServerError(err) => tracing::warn!(
                    target: SCHEDULER_NATS_TARGET,
                    %client,
                    %err,
                    "scheduler NATS server error"
                ),
                other => tracing::debug!(
                    target: SCHEDULER_NATS_TARGET,
                    %client,
                    event = %other,
                    "scheduler NATS connection event"
                ),
            }
        }
    });

    wamn_broker::nats::connect(
        opts,
        &args.scheduler_nats_url,
        wamn_broker::nats::InitialConnect::RetryTransport,
    )
    .await
}

fn host_environment<'a>(reported: Option<&'a str>, mapped: &str) -> anyhow::Result<&'a str> {
    let namespace = reported.context("host requires the operator pod namespace")?;
    anyhow::ensure!(
        namespace == mapped && !mapped.is_empty(),
        "operator pod namespace differs from the registry environment namespace"
    );
    Ok(namespace)
}

#[cfg(test)]
#[test]
fn host_reports_only_the_mapped_pod_namespace() -> anyhow::Result<()> {
    let mapped = "acme--dev";
    assert_eq!(host_environment(Some(mapped), mapped)?, mapped);
    assert!(host_environment(Some("acme--prod"), mapped).is_err());
    assert!(host_environment(None, mapped).is_err());
    Ok(())
}

pub async fn run(mut args: HostArgs) -> anyhow::Result<()> {
    let startup_started = StdInstant::now();
    let descriptor_soft_limit = wash_runtime::host::quota::raise_descriptor_limit();
    tracing::info!(
        ?descriptor_soft_limit,
        default_max_connections = wash_runtime::host::quota::default_max_connections(),
        default_max_http_ingress_connections =
            wash_runtime::host::quota::default_max_http_ingress_connections(),
        "native descriptor limits initialized"
    );
    let mut settings: Settings = serde_json::from_slice(
        &tokio::fs::read(&args.settings)
            .await
            .with_context(|| format!("read host settings {}", args.settings.display()))?,
    )
    .context("decode host settings")?;
    let budget = shutdown_budget(settings.drain_bound_seconds, args.drain_delay)?;
    anyhow::ensure!(
        args.scheduler_nats_url == args.data_nats_url,
        "scheduler and data NATS URLs must match"
    );
    host_environment(args.environment.as_deref(), &settings.namespace)?;
    tracing::info!(org = %settings.org, env = %settings.env, "loaded host settings");
    let issuer = settings
        .identity_issuer
        .as_deref()
        .context("scheduler NATS signing requires an identity issuer")?;
    let pod_name = std::env::var("POD_NAME").context("read POD_NAME for the host ID")?;
    let mut host_builder = wash_runtime::host::HostBuilder::default()
        .with_id(pod_name)?
        .with_label("hostgroup", &args.host_group);
    for (key, value) in project_labels(&settings.projects) {
        host_builder = host_builder.with_label(key, value);
    }

    // Trust roots are a property of the host, not of any one pull, so they are
    // installed once here rather than carried to every construction site. This
    // must run before anything can pull: it is what the ClusterHost's own
    // workload pulls consult, and it is the call that validates the bundles, so
    // a host pointed at an unreadable or unusable CA refuses here instead of
    // starting and rejecting every pull from the registry it was given.
    let oci_ca_paths = std::mem::take(&mut args.oci_ca_paths);
    if !oci_ca_paths.is_empty() {
        wash_runtime::oci::set_extra_ca_certificates(&oci_ca_paths)
            .context("trust the configured OCI CA bundles")?;
    }

    let router_owner = std::env::var("HOSTNAME")
        .ok()
        .filter(|owner| !owner.is_empty())
        .unwrap_or_else(|| "wamn-host".to_owned());

    let scheduler_nats_client = connect_scheduler_nats(
        &args,
        args.host_name.as_deref().unwrap_or(&router_owner),
        issuer,
        &settings.identity_ca,
    )
    .await?;
    let host_memory = host_memory(&args)?;
    let engine = build_engine_with_host_memory(
        &args.wasm_proposals,
        host_memory,
        args.guest_memory_mode,
        args.socket_egress,
    )?;
    let workload_drain = Arc::new(commands::WorkloadDrain::default());
    let Plugins {
        handlers,
        native_event_bindings,
        postgres,
        operations,
        files,
        updates,
        routing,
        workflow,
        topics,
        pools,
    } = plugins(
        &mut settings,
        &args,
        &host_memory,
        Arc::clone(&workload_drain),
    )
    .await?;
    let host_config = HostConfig::default()
        .with_allow_oci_insecure(settings.insecure_registry)
        .with_oci_pull_timeout(Some(Duration::from_secs(30)))
        .with_oci_cache_dir(args.oci_cache_dir.clone())
        .with_oci_ca_paths(oci_ca_paths);
    for plugin in handlers {
        host_builder = host_builder.with_plugin(plugin)?;
    }
    host_builder = host_builder.with_plugin_bindings(native_event_bindings);
    let mut builder = host_builder
        .with_engine(engine)
        .with_config(host_config)
        .with_meters(Meters::new(MeterKind::Duration))
        .with_environment(&settings.namespace);
    if let Some(host_name) = &args.host_name {
        builder = builder.with_hostname(host_name);
    }
    let silence_budget = wash_runtime::washlet::liveness_silence(
        wash_runtime::washlet::ClusterHostBuilder::default().heartbeat_interval(),
    );
    let liveness = Liveness::new(silence_budget);
    let probe_state = ProbeState::default().with_liveness(Arc::clone(&liveness));
    let (stop_http, stopping) = tokio::sync::watch::channel(false);
    let (ingress_server, http_handler, router) =
        ingress(&args, stopping, files, updates, routing, workflow).await?;
    let ingress_connections = ingress_server.connection_limit();
    probe_state.register(Arc::new(ingress_connections.clone()));
    builder = builder.with_http_handler(http_handler);
    let probe_listener = match args.probe_addr {
        Some(address) => Some(probes::bind(address).await?),
        None => None,
    };

    let prepared_host = builder.build().context("failed to build native host")?;
    tracing::info!(
        "wamn-host starting (base plugins: wasi:config, wamn:log, wasi:logging, wasi:otel, wamn:postgres, wamn:ingress)"
    );
    let mut probe_tasks = tokio::task::JoinSet::new();
    if let Some(listener) = probe_listener {
        probe_tasks.spawn(probes::serve(
            listener,
            probe_state.clone(),
            std::future::pending(),
        ));
    }
    let native_host = prepared_host
        .start()
        .await
        .context("failed to start native host")?;
    let mut control_builder =
        AttachedHostControl::builder(Arc::clone(&native_host), Arc::new(scheduler_nats_client))
            .with_host_group(args.host_group)
            .with_liveness(Arc::clone(&liveness))
            .with_handler(Arc::new(commands::Commands {
                drain: Arc::clone(&workload_drain),
                router,
                operations,
            }));
    if let Some(starts) = args.max_concurrent_starts {
        control_builder = control_builder.with_max_concurrent_starts(starts);
    }
    let control = match control_builder.attach().await {
        Ok(control) => control,
        Err(error) => {
            Arc::clone(&native_host).stop().await?;
            return Err(error.context("attach host control"));
        }
    };
    probe_state.started();
    tracing::info!(
        elapsed_ms = %startup_started.elapsed().as_millis(),
        "wamn-host runtime startup completed"
    );
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let signal = async {
        tokio::select! {
            signal = tokio::signal::ctrl_c() => signal.context("receive SIGINT"),
            _ = sigterm.recv() => Ok(()),
        }
    };
    let listener_gone = async {
        tokio::select! {
            () = ingress_connections.stopped() => Err(anyhow::anyhow!("native HTTP ingress stopped unexpectedly")),
            error = watch_probes(&mut probe_tasks) => Err(error),
        }
    };
    let control_gone = async {
        tokio::select! {
            result = control.stopped() => result.and(Err(anyhow::anyhow!("host control stopped unexpectedly"))),
            error = wamn_engine::lifecycle::watch_liveness(&liveness, None, silence_budget) => Err(error),
        }
    };
    let result = stop_combined_after(
        signal,
        listener_gone,
        control_gone,
        drain_ingress(&ingress_server),
        workload_drain.stop_workloads(&native_host),
        clean_up_native(
            &postgres,
            control.shutdown(),
            async { Arc::clone(&native_host).stop().await },
            topics.drain(),
        ),
        Shutdown {
            stop_http,
            probes: &probe_state,
            workload_drain: &workload_drain,
            pools: &pools,
            delay: args.drain_delay,
            budget,
        },
    )
    .await;
    drop(control);
    probe_tasks.abort_all();
    let probe_result = wamn_engine::lifecycle::bounded_cleanup(PROBE_CLEANUP_BUDGET, async {
        while probe_tasks.join_next().await.is_some() {}
        Ok(())
    })
    .await;
    result.and(probe_result)
}

struct Plugins {
    handlers: Vec<Arc<dyn plugin::HostPlugin>>,
    native_event_bindings: plugin::PluginBindings,
    postgres: Arc<OperationHost>,
    operations: Arc<wamn_engine::operation::WamnOperation>,
    files: Arc<files::Files>,
    updates: Arc<updates::Updates>,
    routing: Arc<IngressRouting>,
    workflow: Arc<workflow::Workflow>,
    topics: Arc<TopicSender>,
    pools: Arc<WamnPostgres>,
}

async fn plugins(
    settings: &mut Settings,
    args: &HostArgs,
    host_memory: &HostMemoryBudgets,
    workload_drain: Arc<commands::WorkloadDrain>,
) -> anyhow::Result<Plugins> {
    let source = tokio::fs::read_to_string(&args.user_config)
        .await
        .with_context(|| {
            format!(
                "read the host configuration file {}",
                args.user_config.display()
            )
        })?;
    let pools = Arc::new(WamnPostgres::from_host_config(
        std::mem::take(&mut settings.projects),
        std::mem::take(&mut settings.database_credential_root),
        wamn_app::MAX_HOST_CALL_MS,
        settings.guest_pool_size,
    )?);
    let envelope = settings
        .oauth_encryption
        .as_ref()
        .map(|config| match config {
            wamn_envelope::encryption::Configuration::Local => {
                wamn_key::from_file(Path::new(OAUTH_KEY))
            }
            wamn_envelope::encryption::Configuration::Gcp { project, region } => {
                wamn_key::from_kms(project, region)
            }
        })
        .transpose()?
        .map(Arc::new);
    let authorization =
        Arc::new(Authorization::new(Arc::clone(&pools)).with_oauth_encryption(envelope));
    let store_origin = settings
        .object_store_origin
        .as_deref()
        .map(str::parse)
        .transpose()
        .context("parse the platform object store origin")?;
    let storage = Arc::new(wamn_blobstore::client::ObjectStorage::new(store_origin));
    let native = Arc::new(wamn_broker::nats::NativeConnection {
        server: args.data_nats_url.clone(),
        context: tokio::sync::OnceCell::new(),
    });
    let topics = Arc::new(TopicSender::new(Arc::clone(&native), HELD_BYTES));
    let postgres = Arc::new(
        OperationHost::new(
            Arc::clone(&pools),
            Arc::clone(&authorization),
            host_memory.default_heap_memory,
            Arc::clone(&storage),
        )
        .with_topic_sender(Arc::clone(&topics))
        .with_capture_throttle(settings.capture_throttle, pools.host_databases())?,
    );
    let integration = Arc::new(wamn_plugin::integrations::IntegrationBound::new(
        Arc::clone(&authorization),
    ));
    let mut options = wamn_broker::nats::tls_options(
        async_nats::ConnectOptions::new(),
        args.data_nats_tls_ca.as_deref(),
    );
    if let Some(path) = &args.data_nats_creds {
        options = wamn_broker::nats::credentials_options(options, path).await?;
    }
    let edge = wamn_broker::nats::connect(
        options,
        &args.data_nats_url,
        wamn_broker::nats::InitialConnect::RetryTransport,
    )
    .await?;
    let connection_http = Arc::new(
        wamn_plugin::bound_http::ConnectionHttp::new(
            Arc::clone(&postgres.scopes),
            Arc::new(wamn_http::transport::HttpTransport::new()?),
            &wamn_plugin::host_policy::CONNECTION_HOST_POLICY,
        )
        .with_edge(edge),
    );
    let blobstore = Arc::new(wamn_plugin::blobstore::WamnBlobstore::new(
        Arc::clone(&postgres.scopes),
        storage,
    ));
    let files = Arc::new(files::Files::new(
        Arc::clone(&postgres),
        Arc::clone(&authorization),
    ));
    let logging = Arc::new(wamn_plugin::log::Logger::new(Arc::clone(&postgres.scopes)));
    let verifier = settings
        .identity_issuer
        .as_deref()
        .map(|issuer| {
            wamn_authentication::access_token::org_access_token_verifier(
                issuer,
                &settings.org,
                &settings.identity_ca,
            )
        })
        .transpose()?;
    let authentication = Arc::new(PlatformRouteAuthenticator::new(authorization, verifier));
    let ingress_routing =
        IngressRouting::new(Arc::clone(&postgres.scopes), wamn_plugin::inbound::write)
            .with_authenticator(authentication as Arc<_>);
    let ingress_routing = Arc::new(ingress_routing);
    let operations = Arc::new(wamn_engine::operation::WamnOperation::new(
        Arc::clone(&postgres) as Arc<dyn plugin::HostPlugin>,
        Arc::clone(&postgres.scopes),
    ));
    let native_event_bindings = plugin_bindings(args, &source)?;
    let updates = Arc::new(updates::Updates::new(
        Arc::clone(&native),
        Arc::clone(&workload_drain),
    ));
    let workflow = Arc::new(workflow::Workflow::new(
        Arc::clone(&postgres),
        Arc::clone(&pools),
        Arc::clone(&operations),
        native,
        workload_drain,
    ));
    let handlers: Vec<Arc<dyn plugin::HostPlugin>> = vec![
        Arc::new(
            plugin::wasi_config::DynamicConfig::builder()
                .copy_environment(true)
                .build(),
        ),
        logging,
        blobstore,
        integration,
        connection_http,
        Arc::new(plugin::wasi_otel::WasiOtel::default()),
        Arc::clone(&operations) as Arc<dyn plugin::HostPlugin>,
        Arc::clone(&workflow) as Arc<dyn plugin::HostPlugin>,
        Arc::clone(&postgres) as Arc<dyn plugin::HostPlugin>,
        // Keep routes in memory. PAT authentication reads grants from the project pool.
        Arc::clone(&ingress_routing) as Arc<dyn plugin::HostPlugin>,
        Arc::new(
            plugin::wasmcloud_nats::WasmcloudNats::new()
                .with_ignore_discovered_servers(true)
                .with_memory_budget(host_memory.max_guest_memory)
                .with_lattice_prefixes(vec![
                    format!("{}.", wash_runtime::washlet::HOST_API_PREFIX),
                    format!("{}.", wash_runtime::washlet::OPERATOR_API_PREFIX),
                ]),
        ),
    ];
    Ok(Plugins {
        handlers,
        native_event_bindings,
        postgres,
        operations,
        files,
        updates,
        routing: ingress_routing,
        workflow,
        topics,
        pools,
    })
}

async fn ingress(
    args: &HostArgs,
    stopping: tokio::sync::watch::Receiver<bool>,
    files: Arc<files::Files>,
    updates: Arc<updates::Updates>,
    routing: Arc<IngressRouting>,
    workflow: Arc<workflow::Workflow>,
) -> anyhow::Result<(
    Arc<Ingress<ExpectedHostRouter>>,
    Arc<platform_http::PlatformHttp>,
    ExpectedHostRouter,
)> {
    // Only the HTTP workload supplies its host name.
    let router = expected_host_router(None, stopping.clone());
    let mut ingress = Ingress::builder(router.clone(), args.http_addr);
    if let Some(max) = args.max_http_ingress_connections {
        ingress = ingress.max_connections(max);
    }
    if let (Some(cert), Some(key)) = (&args.tls_cert_path, &args.tls_key_path) {
        // Match the wasmCloud runtime chart's default interval.
        ingress = ingress.tls(TlsConfig::new(cert, key).with_reload_interval(Duration::from_secs(30))?);
    }
    let server = Arc::new(ingress.build().await?);
    let handler = Arc::new(platform_http::PlatformHttp::new(
        Arc::clone(&server) as Arc<dyn wash_runtime::host::http::HostHandler>,
        files,
        updates,
        routing,
        workflow,
        stopping,
    ));
    Ok((server, handler, router))
}

const PROBE_CLEANUP_BUDGET: Duration = Duration::from_secs(1);
const MIN_INGRESS_DRAIN: Duration = Duration::from_secs(4);
const MIN_DRAIN_DELAY: Duration = Duration::from_secs(5);

/// Reserve teardown time from the shutdown budget so the process can exit
/// before the pod's `terminationGracePeriodSeconds` expires. The release chart
/// sets that value from the drain bound.
fn shutdown_budget(drain_bound_seconds: u64, delay: Duration) -> anyhow::Result<Duration> {
    anyhow::ensure!(
        delay >= MIN_DRAIN_DELAY,
        "drain delay must be at least 5 seconds"
    );
    let exit_reserve = PROBE_CLEANUP_BUDGET
        + wash_runtime::observability::FLUSH_BUDGET
        + wamn_observability::LOG_FLUSH_BUDGET
        + wamn_engine::lifecycle::RUNTIME_SHUTDOWN_BUDGET;
    // Allow four seconds for ingress and two seconds each for workloads and native cleanup.
    let minimum = delay.saturating_add(exit_reserve + MIN_INGRESS_DRAIN * 2);
    let minimum_seconds = minimum
        .as_secs()
        .saturating_add(u64::from(minimum.subsec_nanos() != 0));
    anyhow::ensure!(
        Duration::from_secs(drain_bound_seconds) >= minimum,
        "drain_bound_seconds is {drain_bound_seconds}, but its minimum is {minimum_seconds} seconds"
    );
    Ok(Duration::from_secs(drain_bound_seconds).saturating_sub(exit_reserve))
}

async fn drain_ingress(ingress: &Ingress<ExpectedHostRouter>) -> anyhow::Result<()> {
    let draining_connections = ingress.connection_limit();
    ingress.stop().await.context("stop HTTP admission")?;
    draining_connections.drained().await;
    Ok(())
}

async fn watch_probes(tasks: &mut tokio::task::JoinSet<()>) -> anyhow::Error {
    match tasks.join_next().await {
        Some(Ok(())) => anyhow::anyhow!("native probe listener stopped unexpectedly"),
        Some(Err(error)) => anyhow::Error::new(error).context("native probe listener failed"),
        None => std::future::pending().await,
    }
}

tokio::task_local! {
    static FIRST_NATIVE_ERROR: std::cell::OnceCell<anyhow::Error>;
}

/// This function must run inside the `FIRST_NATIVE_ERROR` scope.
/// It returns `Ok(())` even on failure because `stop_combined_after` takes
/// the first error from that scope.
async fn stop_native_after_control(
    stop_control: impl Future<Output = anyhow::Result<()>>,
    stop_host: impl Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    let report = |phase: &str, error| {
        log_shutdown_failure(phase, &error);
        let _ = FIRST_NATIVE_ERROR.with(|first| first.set(error));
    };
    // Like wasmCloud when control owns the host, stop it even after a control error.
    if let Err(error) = stop_control.await.context("shut down host control") {
        report("control shutdown", error);
    }
    if let Err(error) = stop_host.await {
        report("host stop", error);
    }
    Ok(())
}

fn log_shutdown_failure(phase: &str, error: &anyhow::Error) {
    tracing::error!(phase, %error, "combined host cleanup failed");
}

/// Clean up after the workloads stop, or after their time to stop ends.
async fn clean_up_native(
    postgres: &OperationHost,
    stop_control: impl Future<Output = anyhow::Result<()>>,
    stop_host: impl Future<Output = anyhow::Result<()>>,
    drain_topics: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    // Writes needed fresh capture readings until now. A sampler that continues
    // can hold a pool connection until the shutdown deadline.
    postgres.stop_capture_samplers();
    // The control and the topic sender do not depend on each other. Send the
    // remaining messages also if the control does not stop.
    let (native, ()) = tokio::join!(
        stop_native_after_control(stop_control, stop_host),
        drain_topics,
    );
    native
}

struct Shutdown<'a> {
    stop_http: tokio::sync::watch::Sender<bool>,
    probes: &'a ProbeState,
    workload_drain: &'a commands::WorkloadDrain,
    pools: &'a WamnPostgres,
    delay: Duration,
    budget: Duration,
}

async fn stop_combined_after(
    signal: impl Future<Output = anyhow::Result<()>>,
    listener_gone: impl Future<Output = anyhow::Result<()>>,
    control_gone: impl Future<Output = anyhow::Result<()>>,
    stop_ingress: impl Future<Output = anyhow::Result<()>>,
    stop_workloads: impl Future<Output = anyhow::Result<()>>,
    cleanup: impl Future<Output = anyhow::Result<()>>,
    shutdown: Shutdown<'_>,
) -> anyhow::Result<()> {
    tokio::pin!(listener_gone, control_gone);
    let mut result = tokio::select! {
        biased;
        error = &mut control_gone => error,
        error = &mut listener_gone => error,
        result = signal => result,
    };
    let started = Instant::now();
    let deadline = started + shutdown.budget;
    let delay = if result.is_ok() {
        shutdown.delay
    } else {
        Duration::ZERO
    };
    let reserve = shutdown.budget.saturating_sub(delay) / 4;
    let http_deadline = deadline - reserve * 2;
    let commit_deadline = http_deadline + reserve / 2;
    let workload_deadline = deadline - reserve;
    shutdown.probes.drain();
    shutdown.workload_drain.begin_drain();
    tracing::info!(
        budget_secs = shutdown.budget.as_secs(),
        "shutting down wamn-host"
    );
    let cleanup_result = shutdown
        .pools
        .drain_until(deadline, async {
            if !delay.is_zero() {
                tokio::select! {
                    biased;
                    error = &mut control_gone => result = error,
                    error = &mut listener_gone => result = error,
                    () = async {
                        // Keep the full routing delay after the last workload report.
                        // Reserve time for open connections even if the operator is absent.
                        let report_deadline = http_deadline - MIN_INGRESS_DRAIN - delay;
                        let reports = shutdown.workload_drain.wait_for_drain_reports();
                        if tokio::time::timeout_at(report_deadline, reports).await.is_err() {
                            tracing::warn!("operator did not request all workload statuses before the drain deadline");
                        }
                        tokio::time::sleep(delay).await;
                    } => {},
                }
            }
            shutdown.stop_http.send_replace(true);
            let http = tokio::time::timeout_at(http_deadline, stop_ingress)
                .await
                .context("ingress connections exceeded the drain bound")
                .and_then(std::convert::identity)
                .inspect_err(|error| log_shutdown_failure("http drain", error));
            let commits = tokio::time::timeout_at(
                commit_deadline,
                shutdown.workload_drain.wait_for_admitted_commits(),
            )
            .await
            .context("admitted workflow commits exceeded the drain bound")
            .inspect_err(|error| log_shutdown_failure("commit wait", error));
            let workloads = tokio::time::timeout_at(workload_deadline, stop_workloads)
                .await
                .context("workload stops exceeded the drain bound")
                .and_then(std::convert::identity)
                .inspect_err(|error| log_shutdown_failure("workload stops", error));
            if result.is_ok()
                && let std::task::Poll::Ready(error) = futures_util::poll!(&mut control_gone)
            {
                result = error;
            }
            // Keep the first failure even if the host or topic drain outlasts the deadline.
            let mut cleanup = std::pin::pin!(FIRST_NATIVE_ERROR.scope(Default::default(), cleanup));
            let native = tokio::time::timeout_at(deadline, cleanup.as_mut())
                .await
                .context("native cleanup exceeded the drain bound")
                .inspect_err(|error| log_shutdown_failure("native cleanup", error))
                .and_then(std::convert::identity);
            let native = cleanup
                .take_value()
                .and_then(std::cell::OnceCell::into_inner)
                .map_or(native, Err);
            http.and(commits).and(workloads).and(native)
        })
        .await;
    result.and(cleanup_result)
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use http_body_util::{BodyExt as _, Empty};

    use super::*;

    #[test]
    fn host_labels_only_configured_projects() {
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "org": "acme", "env": "dev", "namespace": "acme--dev",
            "drain_bound_seconds": 30, "identity_ca": "/ca",
            "insecure_registry": false, "database_credential_root": "/db",
            "projects": {
                "orders": {"host": "db", "port": 5432, "database": "orders", "logins": {}},
                "sales": {"host": "db", "port": 5432, "database": "sales", "logins": {}}
            }
        }))
        .unwrap();
        let labels = project_labels(&settings.projects).collect::<Vec<_>>();
        assert_eq!(labels.len(), settings.projects.len());
        for project in settings.projects.keys() {
            assert!(labels.contains(&(project_host_label(project), PROJECT_HOST_LABEL_VALUE)));
        }
    }

    pub(super) fn test_pools() -> WamnPostgres {
        WamnPostgres::with_provider(Arc::new(wamn_postgres::StaticCredentialProvider::default()))
    }

    async fn http_client(
        address: SocketAddr,
    ) -> hyper::client::conn::http1::SendRequest<Empty<hyper::body::Bytes>> {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let (sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(connection);
        sender
    }

    #[tokio::test(start_paused = true)]
    async fn signal_drains_readiness_then_bounds_the_wait_for_idle_connections() {
        let listener = probes::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let address = listener.local_addr().unwrap();
        let probes = ProbeState::default();
        probes.started();
        let probe_task = tokio::spawn(probes::serve(
            listener,
            probes.clone(),
            std::future::pending(),
        ));
        let readiness_status = || async {
            http_client(address)
                .await
                .send_request(hyper::Request::get("/readyz").body(Empty::new()).unwrap())
                .await
                .unwrap()
                .status()
        };
        assert_eq!(readiness_status().await, hyper::StatusCode::OK);

        let (stop_http, stopping) = tokio::sync::watch::channel(false);
        let ingress = Ingress::new(
            expected_host_router(None, stopping.clone()),
            "127.0.0.1:0".parse().unwrap(),
        )
        .await
        .unwrap();
        ingress.start().await.unwrap();
        let mut client = http_client(ingress.addr()).await;
        let request = || {
            hyper::Request::get("/")
                .header(hyper::header::HOST, "unbound.test")
                .body(Empty::new())
                .unwrap()
        };
        assert_eq!(client.send_request(request()).await.unwrap().status(), 404);

        let workload_drain = commands::WorkloadDrain::default();
        let pools = test_pools();
        let started = Instant::now();
        let delay = Duration::from_secs(5);
        assert!(shutdown_budget(18, Duration::from_secs(4)).is_err());
        assert!(shutdown_budget(17, delay).is_err());
        let budget = shutdown_budget(18, delay).unwrap();
        let mut shutdown = std::pin::pin!(stop_combined_after(
            async { Ok(()) },
            std::future::pending(),
            std::future::pending(),
            drain_ingress(&ingress),
            async {
                assert_eq!(started.elapsed(), Duration::from_secs(9));
                std::future::pending().await
            },
            async {
                assert_eq!(started.elapsed(), Duration::from_secs(11));
                std::future::pending().await
            },
            Shutdown {
                stop_http,
                probes: &probes,
                workload_drain: &workload_drain,
                pools: &pools,
                delay,
                budget,
            },
        ));

        assert!(futures_util::poll!(&mut shutdown).is_pending());
        assert_eq!(
            readiness_status().await,
            hyper::StatusCode::SERVICE_UNAVAILABLE
        );
        tokio::time::advance(delay.checked_sub(Duration::from_millis(1)).unwrap()).await;
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        assert_eq!(client.send_request(request()).await.unwrap().status(), 404);

        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        let refused = client.send_request(request()).await.unwrap();
        assert_eq!(refused.status(), hyper::StatusCode::SERVICE_UNAVAILABLE);
        refused.into_body().collect().await.unwrap();
        let error = shutdown.await.unwrap_err();
        assert!(error.is::<tokio::time::error::Elapsed>());
        assert_eq!(started.elapsed(), budget);
        drop(client);
        probe_task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn connection_drain_preserves_a_response_to_a_slow_reader() {
        use wash_runtime::host::http::IngressRoute;

        let (stop_http, stopping) = tokio::sync::watch::channel(false);
        let ingress = Ingress::new(
            expected_host_router(None, stopping.clone()),
            "127.0.0.1:0".parse().unwrap(),
        )
        .await
        .unwrap();
        let (sender, mut jobs) = tokio::sync::mpsc::channel(1);
        ingress
            .on_service_http_resolved("app", &[IngressRoute::ingress("app.test")], sender)
            .await
            .unwrap();
        ingress.start().await.unwrap();

        let mut client = http_client(ingress.addr()).await;
        let request = hyper::Request::get("/")
            .header(hyper::header::HOST, "app.test")
            .header(hyper::header::CONNECTION, "close")
            .body(Empty::new())
            .unwrap();
        let mut response = std::pin::pin!(client.send_request(request));
        assert!(futures_util::poll!(&mut response).is_pending());
        let job = jobs.recv().await.unwrap();

        let workload_drain = commands::WorkloadDrain::default();
        let probes = ProbeState::default();
        let pools = test_pools();
        let delay = Duration::from_secs(5);
        let budget = shutdown_budget(18, delay).unwrap();
        let mut shutdown = std::pin::pin!(stop_combined_after(
            async { Ok(()) },
            std::future::pending(),
            std::future::pending(),
            drain_ingress(&ingress),
            async { Ok(()) },
            async { Ok(()) },
            Shutdown {
                stop_http,
                probes: &probes,
                workload_drain: &workload_drain,
                pools: &pools,
                delay,
                budget,
            },
        ));
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        tokio::time::advance(delay).await;
        assert!(futures_util::poll!(&mut shutdown).is_pending());

        // A single response frame exceeds the socket buffers while the client waits.
        let payload = hyper::body::Bytes::from(vec![b'a'; 8 * 1024 * 1024]);
        let body = http_body_util::Full::new(payload.clone())
            .map_err(|never| match never {})
            .boxed_unsync();
        job.resp_tx.send(Ok(hyper::Response::new(body))).unwrap();
        let (shutdown_result, received) = tokio::join!(shutdown, async {
            response
                .await
                .unwrap()
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
        });
        shutdown_result.unwrap();
        assert!(received == payload);
    }

    #[derive(Debug)]
    struct UnexpectedStop;

    impl std::fmt::Display for UnexpectedStop {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unexpected stop")
        }
    }

    impl std::error::Error for UnexpectedStop {}

    #[tokio::test(start_paused = true)]
    async fn failure_refuses_http_without_waiting_for_the_drain_delay() {
        let (stop_http, stopping) = tokio::sync::watch::channel(false);
        let probes = ProbeState::default();
        let workload_drain = commands::WorkloadDrain::default();
        let pools = test_pools();
        let started = Instant::now();
        let result = stop_combined_after(
            std::future::pending(),
            async { Err(UnexpectedStop.into()) },
            std::future::pending(),
            async {
                assert!(*stopping.borrow());
                assert_eq!(started.elapsed(), Duration::ZERO);
                Ok(())
            },
            async { Ok(()) },
            async { Ok(()) },
            Shutdown {
                stop_http,
                probes: &probes,
                workload_drain: &workload_drain,
                pools: &pools,
                delay: Duration::from_secs(5),
                budget: Duration::from_secs(12),
            },
        )
        .await;
        assert!(result.unwrap_err().is::<UnexpectedStop>());
    }

    #[tokio::test(start_paused = true)]
    async fn probe_failure_ends_the_signal_delay() {
        let (stop_http, stopping) = tokio::sync::watch::channel(false);
        let probes = ProbeState::default();
        let listener = probes::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let mut tasks = tokio::task::JoinSet::new();
        let probe = tasks.spawn(probes::serve(
            listener,
            probes.clone(),
            std::future::pending(),
        ));
        let workload_drain = commands::WorkloadDrain::default();
        let pools = test_pools();
        let delay = Duration::from_secs(5);
        let mut shutdown = std::pin::pin!(stop_combined_after(
            async { Ok(()) },
            async { Err(watch_probes(&mut tasks).await) },
            std::future::pending(),
            async { Ok(()) },
            async { Ok(()) },
            async { Ok(()) },
            Shutdown {
                stop_http,
                probes: &probes,
                workload_drain: &workload_drain,
                pools: &pools,
                delay,
                budget: shutdown_budget(18, delay).unwrap(),
            },
        ));
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        assert!(!*stopping.borrow());
        tokio::time::advance(Duration::from_secs(1)).await;
        let failed_at = Instant::now();
        probe.abort();
        let error = shutdown.await.unwrap_err();
        assert!(
            error
                .downcast_ref::<tokio::task::JoinError>()
                .unwrap()
                .is_cancelled()
        );
        assert!(*stopping.borrow());
        assert_eq!(Instant::now(), failed_at);
    }

    #[tokio::test(start_paused = true)]
    async fn dead_control_skips_waiting_for_operator_stops() {
        let (stop_http, _) = tokio::sync::watch::channel(false);
        let probes = ProbeState::default();
        let workload_drain = commands::WorkloadDrain::default();
        let pools = test_pools();
        let started = Instant::now();
        workload_drain.start_for_test("app");
        let result = stop_combined_after(
            std::future::pending(),
            std::future::pending(),
            async { Err(UnexpectedStop.into()) },
            async { Ok(()) },
            async { Ok(()) },
            async {
                assert_eq!(started.elapsed(), Duration::ZERO);
                Ok(())
            },
            Shutdown {
                stop_http,
                probes: &probes,
                workload_drain: &workload_drain,
                pools: &pools,
                delay: Duration::from_secs(5),
                budget: Duration::from_secs(12),
            },
        )
        .await;
        assert!(result.unwrap_err().is::<UnexpectedStop>());
    }

    /// Start the capture sampler of `project`, as a workload start does.
    async fn sampled_host(
        pools: &Arc<WamnPostgres>,
        project: &wamn_registry::ProjectId,
        database: &str,
    ) -> OperationHost {
        let host = OperationHost::new(
            Arc::clone(pools),
            Arc::new(Authorization::new(Arc::clone(pools))),
            MEMORY_CAP_BYTES as u64,
            Arc::default(),
        )
        .with_capture_throttle(
            wamn_plugin::capture::Settings::default(),
            [(project, database)],
        )
        .unwrap();
        host.monitor_capture(project).await;
        host
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_ends_promptly_with_an_unreachable_database() {
        // The listener completes each connection and never answers it.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let project: wamn_registry::ProjectId = "billing".parse().unwrap();
        let database = wamn_registry::name::project_env_database_name(
            &"acme".parse().unwrap(),
            &project,
            &"dev".parse().unwrap(),
            &"a1b2c3d4".parse().unwrap(),
        );
        let mut provider = wamn_postgres::StaticCredentialProvider::default();
        provider.insert(
            project.clone(),
            wamn_postgres::ProjectConfig {
                credentials: wamn_postgres::ClassCredentials::default().with_class(
                    wamn_identity_protocol::AuthorityClass::Platform,
                    format!("postgres://platform@{address}/{database}"),
                ),
                guest_pool_max_size: 1,
                platform_pool_max_size: 1,
                wait_timeout_ms: 2000,
                statement_timeout_ms: 2000,
            },
        );
        let pools = Arc::new(WamnPostgres::with_provider(Arc::new(provider)));
        let postgres = sampled_host(&pools, &project, &database).await;

        let (stop_http, _) = tokio::sync::watch::channel(false);
        let delay = Duration::from_secs(5);
        let started = Instant::now();
        stop_combined_after(
            async { Ok(()) },
            std::future::pending(),
            std::future::pending(),
            async { Ok(()) },
            async { Ok(()) },
            clean_up_native(&postgres, async { Ok(()) }, async { Ok(()) }, async {}),
            Shutdown {
                stop_http,
                probes: &ProbeState::default(),
                workload_drain: &commands::WorkloadDrain::default(),
                pools: &pools,
                delay,
                budget: shutdown_budget(300, delay).unwrap(),
            },
        )
        .await
        .unwrap();
        assert!(started.elapsed() < delay + Duration::from_secs(1));
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn a_write_during_the_drain_delay_is_accepted() -> anyhow::Result<()> {
        use wamn_test_infrastructure::database;

        let db = database::project().await?;
        let project = wamn_registry::name::project_database_key(&db.database)
            .unwrap()
            .triple()
            .project;
        let pools = Arc::new(database::local_store(&db)?);
        let postgres = sampled_host(&pools, &project, &db.database).await;

        let (stop_http, _) = tokio::sync::watch::channel(false);
        // A reading from before the drain expires within this delay.
        let delay = Duration::from_secs(5);
        stop_combined_after(
            async { Ok(()) },
            std::future::pending(),
            std::future::pending(),
            async {
                assert_eq!(postgres.capture_retry_ms(&project), None);
                Ok(())
            },
            async { Ok(()) },
            clean_up_native(&postgres, async { Ok(()) }, async { Ok(()) }, async {}),
            Shutdown {
                stop_http,
                probes: &ProbeState::default(),
                workload_drain: &commands::WorkloadDrain::default(),
                pools: &pools,
                delay,
                budget: shutdown_budget(300, delay)?,
            },
        )
        .await
    }

    #[derive(Debug, clap::Parser)]
    struct TestCli {
        #[command(flatten)]
        args: HostArgs,
    }

    /// Parse `arguments` with the chart's required settings and broker arguments.
    fn parse<I, T>(arguments: I) -> Result<TestCli, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString>,
    {
        let mut arguments: Vec<std::ffi::OsString> =
            arguments.into_iter().map(Into::into).collect();
        for prefix in ["--settings=", "--scheduler-nats-url=", "--data-nats-url="] {
            if !arguments
                .iter()
                .any(|argument| argument.to_string_lossy().starts_with(prefix))
            {
                let value = if prefix == "--settings=" {
                    "/settings.json"
                } else {
                    "nats://wamn-nats.platform.svc.cluster.local:4222"
                };
                arguments.push(format!("{prefix}{value}").into());
            }
        }
        TestCli::try_parse_from(arguments)
    }

    #[test]
    fn the_chart_binding_inherits_the_data_connection_and_keeps_its_grants() {
        use plugin::HostPlugin as _;

        let args = parse([
            "wamn-host",
            "--data-nats-url=nats://wamn-nats.platform.svc.cluster.local:4222",
            "--data-nats-tls-ca=/data-cert/ca.crt",
        ])
        .unwrap()
        .args;
        let source = r"
host:
  plugins:
    - id: wasmcloud-nats
      workloadConfig: deny
      bindings:
        events:
          config:
            inbox-prefix: _INBOX_wamn-env-fixture--prod--widgets
            stream-allow: EVT_7_fixture_4_prod_7_widgets
            subject-allow: evt.fixture.prod.widgets.>
";
        let bindings = plugin_bindings(&args, source).unwrap();
        let declared = bindings.for_plugin(plugin::wasmcloud_nats::PLUGIN_NATS_ID);
        let schema = plugin::wasmcloud_nats::binding_schema();
        let native = plugin::wasmcloud_nats::WasmcloudNats::new();
        native.validate_bindings(&declared).unwrap();
        let narrows = |key: &str, ceiling: &str, value: &str| native.narrows(key, ceiling, value);
        let resolve = |name: &str, overrides: &wash_runtime::wit::Config| {
            declared.resolve(name, overrides, &schema, &narrows)
        };
        let events = resolve("events", &wash_runtime::wit::Config::new()).unwrap();
        assert_eq!(
            events.get("servers"),
            Some("nats://wamn-nats.platform.svc.cluster.local:4222")
        );
        assert_eq!(events.get("tls-ca"), Some("/data-cert/ca.crt"));
        assert_eq!(
            events.get("stream-allow"),
            Some("EVT_7_fixture_4_prod_7_widgets")
        );
        assert!(resolve("foreign", &wash_runtime::wit::Config::new()).is_err());
        // The workload configuration policy refuses connection overrides and wider grants.
        for (key, value) in [
            ("servers", "nats://foreign.invalid:4222"),
            ("tls-ca", "/foreign/ca.crt"),
            ("inbox-prefix", "_INBOX_foreign"),
            ("stream-allow", ">"),
            ("subject-allow", ">"),
        ] {
            let overrides = [(key, value)].into_iter().collect();
            resolve("events", &overrides).unwrap_err();
        }
        assert!(
            plugin_bindings(&args, "host:\n  plugins:\n    - id: x\n      image: y\n").is_err()
        );
    }

    #[test]
    fn malformed_binding_configuration_does_not_expose_input() {
        let args = parse(["wamn-host"]).unwrap().args;
        let source = r"
host:
  plugins:
    - id: wasmcloud-nats
      config:
        creds: in-memory-marker
      unexpected: [not valid
";
        let error = plugin_bindings(&args, source).err().unwrap();
        assert!(!format!("{error:#}").contains("in-memory-marker"));
    }

    /// The chart's native memory settings reach `HostMemoryBudgets` intact.
    #[test]
    fn the_native_memory_flags_reach_host_memory_budgets() {
        let arguments = [
            "wamn-host",
            "--guest-memory-mode=count",
            "--max-guest-memory",
            "512Mi",
            "--default-heap-memory",
            "64MiB",
            "--core-instances",
            "7",
        ];
        let mut cli = parse(arguments).expect("the native memory flags parse");
        assert_eq!(cli.args.guest_memory_mode, GuestMemoryMode::Count);
        assert_eq!(
            parse(["wamn-host", "--guest-memory-mode=enforce"])
                .unwrap()
                .args
                .guest_memory_mode,
            GuestMemoryMode::Enforce
        );
        assert_eq!(
            parse(["wamn-host"]).unwrap().args.guest_memory_mode,
            GuestMemoryMode::Enforce
        );
        assert!(parse(["wamn-host", "--guest-memory-mode=off"]).is_err());
        assert_eq!(cli.args.socket_egress, EgressMode::Enforce);
        assert_eq!(
            parse(["wamn-host", "--socket-egress=count"])
                .unwrap()
                .args
                .socket_egress,
            EgressMode::Count
        );
        assert!(parse(["wamn-host", "--socket-egress=off"]).is_err());
        assert_eq!(
            host_memory(&cli.args).expect("memory settings resolve"),
            HostMemoryBudgets {
                max_guest_memory: 512 << 20,
                default_heap_memory: 64 << 20,
                max_memories: 7,
                core_instances: 7,
            },
            "all native memory settings must reach the engine"
        );
        cli.args.max_guest_memory = Some("  ".to_owned());
        assert!(host_memory(&cli.args).is_err());
        cli.args.max_guest_memory = None;
        cli.args.default_heap_memory = "  ".to_owned();
        assert!(host_memory(&cli.args).is_err());
    }
}
