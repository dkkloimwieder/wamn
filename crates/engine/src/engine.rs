//! Shared Wasmtime engine configuration for WAMN hosts.

use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Once};

use wash_runtime::engine::guest_memory::GuestMemoryMode;
use wash_runtime::engine::host_memory::HostMemoryBudgets;
use wash_runtime::engine::{Engine, WasmProposal};
use wash_runtime::host::egress_policy::EgressAddressPolicy;
use wash_runtime::host::quota::PolicyMeters;
use wash_runtime::sockets::policy::{EgressMode, SocketPolicy};

/// Default ceiling for each guest linear memory.
///
/// This becomes `HostMemoryBudgets::default_heap_memory`, which wasmCloud
/// installs as the pooling allocator's `max_memory_size`. It bounds each
/// linear memory. Native store limiters also charge the shared guest budget.
pub const MEMORY_CAP_BYTES: usize = 256 << 20;

/// Default pooling-allocator core-instance budget for one host group.
///
/// Core instances are allocator capacity, not reusable WAMN instances. Guest
/// state remains per-invocation because workload admission keeps `pool_size`
/// at zero.
pub const DEFAULT_CORE_INSTANCES: u32 = 512;

/// Pooling environment knobs that alter residency or decommit cadence without
/// changing allocator capacity.
const ALLOWED_POOLING_ENV: [&str; 5] = [
    "WASMTIME_POOLING_MAX_UNUSED_WASM_SLOTS",
    "WASMTIME_POOLING_DECOMMIT_BATCH_SIZE",
    "WASMTIME_POOLING_ASYNC_STACK_KEEP_RESIDENT",
    "WASMTIME_POOLING_LINEAR_MEMORY_KEEP_RESIDENT",
    "WASMTIME_POOLING_TABLE_KEEP_RESIDENT",
];

/// Build wasmCloud's native memory budgets from WAMN's two capacity knobs.
///
/// `max_guest_memory` remains derived from the container limit. Enforce mode
/// refuses growth beyond that shared budget. WAMN
/// owns the per-memory ceiling and allocator instance count, which are the two
/// values it previously installed through a bespoke pooling configuration.
pub fn host_memory_budgets(
    memory_cap_bytes: usize,
    core_instances: u32,
) -> anyhow::Result<HostMemoryBudgets> {
    let default_heap_memory = u64::try_from(memory_cap_bytes)
        .map_err(|_| anyhow::anyhow!("pool memory cap does not fit in a u64 byte count"))?;
    HostMemoryBudgets::resolve(None, Some(default_heap_memory), None, Some(core_instances))
        .map_err(anyhow::Error::msg)
}

/// Count the core instances that one instantiation of `component_bytes` uses.
/// The count includes core instances in nested components.
pub fn core_instances_of_component(component_bytes: &[u8]) -> anyhow::Result<u32> {
    let mut core_instances = 0_u32;
    for payload in wasmparser::Parser::new(0).parse_all(component_bytes) {
        if let wasmparser::Payload::InstanceSection(section) = payload? {
            for instance in section {
                if let wasmparser::Instance::Instantiate { .. } = instance? {
                    core_instances += 1;
                }
            }
        }
    }
    Ok(core_instances)
}

/// WAMN's compiled default host-memory configuration.
fn default_host_memory_budgets() -> HostMemoryBudgets {
    host_memory_budgets(MEMORY_CAP_BYTES, DEFAULT_CORE_INSTANCES)
        .expect("compiled host-memory defaults are nonzero and fit in u64")
}

/// Build the engine every WAMN host mode uses with the compiled native memory
/// budgets.
///
/// wasmCloud enables epoch interruption and owns its ticker. WAMN configures
/// only its manual stores' deadlines.
pub fn build_engine(proposals: &[WasmProposal]) -> anyhow::Result<Engine> {
    build_engine_with_socket_policy(proposals, host_socket_policy(EgressMode::Enforce))
}

/// The host-level socket policy every wamn engine installs.
///
/// The host's `--socket-egress` selects the mode. The owner ruling of
/// 2026-11-11 makes Enforce the default: it blocks refused traffic. WAMN
/// admission still rejects project components importing `wasi:sockets`.
///
/// The address policy keeps private and special ranges outside the allowed
/// set. Count records these refusals without blocking connections. Enforce
/// applies this same narrowing, including canonical IPv4-mapped addresses.
fn host_socket_policy(egress_mode: EgressMode) -> SocketPolicy {
    SocketPolicy {
        egress_mode,
        meters: Some(PolicyMeters::default().into_metered()),
        egress_addrs: EgressAddressPolicy {
            deny_special: true,
            allow_private: false,
        },
        ..SocketPolicy::default()
    }
}

/// Build the platform engine with an explicit host-level socket policy.
fn build_engine_with_socket_policy(
    proposals: &[WasmProposal],
    socket_policy: SocketPolicy,
) -> anyhow::Result<Engine> {
    build_engine_inner(
        proposals,
        socket_policy,
        default_host_memory_budgets(),
        GuestMemoryMode::Enforce,
        None,
    )
}

/// Build the platform engine with this host group's native memory budgets.
///
/// Serving processes pass their resolved [`HostMemoryBudgets`]. Component
/// admission and tests use [`build_engine`] with the compiled defaults.
pub fn build_engine_with_host_memory(
    proposals: &[WasmProposal],
    host_memory: HostMemoryBudgets,
    guest_memory_mode: GuestMemoryMode,
    egress_mode: EgressMode,
) -> anyhow::Result<Engine> {
    build_engine_inner(
        proposals,
        host_socket_policy(egress_mode),
        host_memory,
        guest_memory_mode,
        None,
    )
}

/// Build the serving engine with a persistent compiled-component cache.
///
/// The caller owns the cache's persistence boundary. Wasmtime validates that
/// the path is absolute and creates it before the engine starts.
pub fn build_engine_with_host_memory_and_compilation_cache(
    proposals: &[WasmProposal],
    host_memory: HostMemoryBudgets,
    guest_memory_mode: GuestMemoryMode,
    egress_mode: EgressMode,
    compilation_cache_dir: &Path,
) -> anyhow::Result<Engine> {
    let mut cache_config = wasmtime::CacheConfig::new();
    cache_config.with_directory(compilation_cache_dir);
    let cache = wasmtime::Cache::new(cache_config).map_err(|error| {
        anyhow::anyhow!(
            "configure Wasmtime compilation cache at {}: {error}",
            compilation_cache_dir.display()
        )
    })?;
    let mut config = wasmtime::Config::new();
    config.cache(Some(cache));
    build_engine_inner(
        proposals,
        host_socket_policy(egress_mode),
        host_memory,
        guest_memory_mode,
        Some(config),
    )
}

fn build_engine_inner(
    proposals: &[WasmProposal],
    socket_policy: SocketPolicy,
    host_memory: HostMemoryBudgets,
    guest_memory_mode: GuestMemoryMode,
    config: Option<wasmtime::Config>,
) -> anyhow::Result<Engine> {
    validate_pooling_capacity_environment(std::env::vars_os().map(|(key, _)| key))?;
    configure_abandoned_call_grace();
    anyhow::ensure!(
        host_memory.max_guest_memory > 0,
        "max guest memory must be greater than zero"
    );
    anyhow::ensure!(
        host_memory.default_heap_memory > 0,
        "default heap memory must be greater than zero"
    );
    anyhow::ensure!(
        host_memory.core_instances > 0,
        "core instances must be greater than zero"
    );

    // The local profiling build sets this existing Cargo knob only for its
    // isolated host target. Ordinary builds keep Wasmtime's default profiler.
    let config = if option_env!("CARGO_PROFILE_RELEASE_DEBUG")
        .is_some_and(|level| !matches!(level, "0" | "none" | "false"))
    {
        let mut config = config.unwrap_or_default();
        config.profiler(wasmtime::ProfilingStrategy::PerfMap);
        Some(config)
    } else {
        config
    };

    let mut builder = Engine::builder()
        .with_host_memory(host_memory)
        .with_guest_memory_mode(guest_memory_mode)
        .with_pooling_allocator(true)
        .with_socket_policy(Arc::new(socket_policy));
    if let Some(config) = config {
        builder = builder.with_config(config);
    }
    for proposal in proposals {
        builder = builder.with_wasm_proposal(*proposal);
    }
    builder.build()
}

/// The wash-runtime setting that names its abandoned-call grace, in whole seconds.
const ABANDONED_CALL_GRACE_ENV: &str = "WASH_ABANDONED_CALL_GRACE_SECS";

/// WAMN's abandoned-call grace: a cancelled call stops at its next epoch yield.
///
/// Since wash-runtime 2.10 (#5565) a dispatched call's store runs in a task of
/// its own, and cancelling the dispatch only signals that task. A guest that
/// never yields to its host keeps the signal unread, so the store drops only
/// when the epoch callback traps the abandoned call, after this grace and as
/// much guest execution again. Upstream's default of 10 seconds holds a
/// cancelled call's memory and capacity for 20 seconds. A WAMN cancellation
/// revokes the call's authority, and a store serves one call at a time, so no
/// other call shares the trap (wamn-i0iy.4).
const ABANDONED_CALL_GRACE_SECS: &str = "0";

/// Configure wash-runtime's abandoned-call grace once, before any store exists.
///
/// wash-runtime reads the grace from its environment only, once, on first use.
/// Every WAMN engine is built here, so the value is set before any dispatch
/// reads it, and an operator's value does not replace it.
fn configure_abandoned_call_grace() {
    static CONFIGURED: Once = Once::new();
    CONFIGURED.call_once(|| {
        // SAFETY: std serializes its own environment reads and writes, and
        // wash-runtime reads this variable through std. The remaining hazard is
        // a concurrent C `getenv`, and engine construction starts none.
        #[expect(
            unsafe_code,
            reason = "std serializes its environment accesses, wash-runtime uses std, and engine construction starts no concurrent C getenv (wamn-i0iy.4)."
        )]
        unsafe { std::env::set_var(ABANDONED_CALL_GRACE_ENV, ABANDONED_CALL_GRACE_SECS) };
    });
}

/// Reject environment entries that can override WAMN's capacity budgets.
///
/// Unknown `WASMTIME_POOLING_*` entries are rejected too. A future wasmCloud
/// capacity knob must be reviewed before an operator can silently activate it;
/// only the known residency/decommit tuning knobs pass through.
fn validate_pooling_capacity_environment(
    keys: impl IntoIterator<Item = OsString>,
) -> anyhow::Result<()> {
    let mut rejected = keys
        .into_iter()
        .map(|key| key.to_string_lossy().into_owned())
        .filter(|key| {
            (key == "WASMTIME_POOLING" || key.starts_with("WASMTIME_POOLING_"))
                && !ALLOWED_POOLING_ENV.contains(&key.as_str())
        })
        .collect::<Vec<_>>();
    rejected.sort_unstable();
    rejected.dedup();
    anyhow::ensure!(
        rejected.is_empty(),
        "pooling capacity is configured through HostMemoryBudgets; remove environment override(s): {}",
        rejected.join(", ")
    );
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use wash_runtime::engine::ctx::{Ctx, SharedCtx};
    use wash_runtime::engine::guest_memory::install_memory_limiter;
    use wash_runtime::host::HostRef;
    use wash_runtime::host::allowed_hosts::AllowedHost;
    use wash_runtime::host::http::{HostHandler, NullServer};
    use wash_runtime::observability::{MeterKind, Meters};
    use wash_runtime::plugin::PluginBindings;
    use wash_runtime::sockets::resolved_names::ResolvedNames;
    use wash_runtime::sockets::{AddrDecision, DenyReason, Plane, SocketAddrUse};
    use wash_runtime::wasmtime::component::Component;
    use wash_runtime::wasmtime::{Instance, Module, Store};
    use wit_component::{ComponentEncoder, StringEncoding, embed_component_metadata};
    use wit_parser::Resolve;

    use super::*;

    const PAGE: usize = 64 * 1024;

    /// A new compilation cache directory beside the test binary, in Cargo's
    /// target directory. The tests do not remove it: after a compile, the
    /// Wasmtime cache worker thread writes a `.stats` file on its own, and
    /// dropping the engine does not wait for that thread
    /// (wasmtime-internal-cache 48.0.2, worker.rs:87; its only wait is
    /// test-only, worker.rs:143). A removal can therefore meet a file that the
    /// worker creates meanwhile (wamn-jcdc). `cargo clean` removes the cache.
    fn cache_test_path() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the test clock is after the Unix epoch")
            .as_nanos();
        std::env::current_exe()
            .expect("the test binary has a path")
            .parent()
            .expect("the test binary is in a directory")
            .join("wamn-wasmtime-cache")
            .join(format!("{}-{nonce}", std::process::id()))
    }

    fn file_count(path: &Path) -> usize {
        fs::read_dir(path)
            .expect("read the compilation cache")
            .map(|entry| entry.expect("read a compilation-cache entry").path())
            .map(|entry| {
                if entry.is_dir() {
                    file_count(&entry)
                } else {
                    1
                }
            })
            .sum()
    }

    /// Every range the address minimum denies, with the reason it is on the list.
    ///
    /// Dropping a range from [`host_socket_policy`] turns the matching row from
    /// a `BlockedRange` refusal into an `Allow`, which is what makes this table
    /// a pin rather than a comment.
    ///
    /// The Kubernetes rows use kind's documented defaults —
    /// `serviceSubnet` 10.96.0.0/16 and `podSubnet` 10.244.0.0/16. ASSUMPTION:
    /// `deploy/infra/kind-config.yaml` declares no `networking` block, so kind
    /// supplies both; no manifest in `deploy/` names a subnet of its own. Each
    /// sits inside 10/8, so the RFC1918 half of the minimum is what covers them.
    const MINIMUM_DENIED: &[(&str, &str)] = &[
        ("IPv4 link-local", "169.254.1.1:443"),
        ("IPv4 cloud metadata", "169.254.169.254:80"),
        ("IPv6 link-local", "[fe80::1]:443"),
        ("IPv6 cloud metadata", "[fd00:ec2::254]:80"),
        ("Kubernetes service network", "10.96.0.1:443"),
        ("Kubernetes pod network", "10.244.0.5:8080"),
        ("RFC1918 10/8", "10.0.0.5:443"),
        ("RFC1918 172.16/12", "172.16.0.1:443"),
        ("RFC1918 192.168/16", "192.168.1.1:443"),
        ("carrier-grade NAT 100.64/10", "100.64.0.1:443"),
        ("IPv6 unique-local fc00::/7", "[fd00::1]:443"),
        // The mapped spellings. A minimum an attacker steps over by writing the
        // same address as `::ffff:…` is not a minimum.
        ("IPv4-mapped cloud metadata", "[::ffff:169.254.169.254]:80"),
        ("IPv4-mapped service network", "[::ffff:10.96.0.1]:443"),
        ("IPv4-mapped RFC1918", "[::ffff:192.168.1.1]:443"),
    ];

    fn socket_addr(text: &str) -> SocketAddr {
        text.parse().expect("a test address parses")
    }

    fn allowed_host(text: &str) -> AllowedHost {
        text.parse().expect("a test allowed-host entry parses")
    }

    /// The address and allowlist policy with enforcement enabled for refusal tests.
    fn opted_in(entries: &[&str]) -> SocketPolicy {
        SocketPolicy {
            allowed_hosts: entries.iter().copied().map(allowed_host).collect(),
            egress_mode: EgressMode::Enforce,
            ..host_socket_policy(EgressMode::Count)
        }
    }

    /// wamn-d0w4: the address layer is a default-deny MINIMUM, not a permissive
    /// pass-through.
    ///
    /// Driven through a `*` allowlist, so layer 1 permits every address here
    /// and every refusal that remains is the minimum's alone. Without that the
    /// empty production allowlist would refuse all of these as `NotPermitted`
    /// and the test would pass with no minimum at all.
    #[test]
    fn the_address_minimum_denies_link_local_metadata_cluster_and_private_ranges() {
        let policy = opted_in(&["*"]);
        for (label, text) in MINIMUM_DENIED {
            let addr = socket_addr(text);
            match policy.decide_for_store(
                SocketAddrUse::TcpConnect,
                addr,
                &ResolvedNames::default(),
            ) {
                AddrDecision::Deny(DenyReason::BlockedRange) => {}
                AddrDecision::Deny(other) => panic!(
                    "{label} ({text}) must be refused by the address minimum, not as {other:?}"
                ),
                AddrDecision::Allow(_) => panic!(
                    "{label} ({text}) is reachable: the address minimum does not cover it, and a \
                     guest's allowed_hosts is again the sole confinement"
                ),
            }
        }
    }

    /// wamn-d0w4, the other half: the minimum is a minimum, not a replacement. A
    /// declared `allowed_hosts` still decides what a guest reaches among the
    /// addresses the minimum permits, in both directions.
    #[test]
    fn a_declared_allowlist_still_conditions_what_the_address_minimum_permits() {
        let policy = opted_in(&["93.184.216.34:443"]);

        match policy.decide_for_store(
            SocketAddrUse::TcpConnect,
            socket_addr("93.184.216.34:443"),
            &ResolvedNames::default(),
        ) {
            AddrDecision::Allow(_) => {}
            AddrDecision::Deny(why) => panic!(
                "a routable address the guest declared must stay reachable; refused as {why:?}"
            ),
        }

        match policy.decide_for_store(
            SocketAddrUse::TcpConnect,
            socket_addr("1.1.1.1:443"),
            &ResolvedNames::default(),
        ) {
            AddrDecision::Deny(DenyReason::NotPermitted) => {}
            AddrDecision::Deny(other) => panic!(
                "an undeclared routable address is refused by the allowlist layer, not {other:?}"
            ),
            AddrDecision::Allow(_) => {
                panic!("the address minimum must not widen what the allowlist granted")
            }
        }
    }

    /// Count allows real egress and records the policy refusal for each operation.
    #[test]
    fn the_host_socket_policy_counts_egress_refusals_and_allows_traffic() {
        let policy = host_socket_policy(EgressMode::Count);
        let meters = policy
            .meters
            .as_ref()
            .expect("the host counts policy refusals");
        let names = ResolvedNames::default();
        for (index, operation) in [
            SocketAddrUse::TcpConnect,
            SocketAddrUse::UdpConnect,
            SocketAddrUse::UdpOutgoingDatagram,
        ]
        .into_iter()
        .enumerate()
        {
            match policy.decide_for_store(operation, socket_addr("93.184.216.34:443"), &names) {
                AddrDecision::Allow(allowed) => assert_eq!(allowed.plane, Plane::Host),
                AddrDecision::Deny(why) => panic!("count must allow {operation:?}: {why:?}"),
            }
            assert_eq!(
                meters.would_deny(DenyReason::NotPermitted),
                index as u64 + 1
            );
            assert_eq!(meters.denied(DenyReason::NotPermitted), 0);
        }
    }

    const SOCKET_GUEST_WORLD: &str = "package test:socket-guest; world guest { \
        import wasi:sockets/instance-network@0.2.12; \
        import wasi:sockets/tcp-create-socket@0.2.12; \
        import wasi:sockets/tcp@0.2.12; \
        export probe: func() -> u32; }";

    /// `probe` returns 0 when start-connect succeeds, `0x100 | error-code`
    /// when start-connect fails, and `0x200 | error-code` when the socket
    /// cannot be created. start-connect only stores the connect future, so no
    /// packet leaves the host even when the policy allows the address.
    const SOCKET_GUEST_WAT: &str = r#"(module
      (import "wasi:sockets/instance-network@0.2.12" "instance-network"
        (func $instance-network (result i32)))
      (import "wasi:sockets/tcp-create-socket@0.2.12" "create-tcp-socket"
        (func $create-tcp-socket (param i32 i32)))
      (import "wasi:sockets/tcp@0.2.12" "[method]tcp-socket.start-connect"
        (func $start-connect (param i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32)))
      (memory (export "memory") 1)
      (func (export "probe") (result i32) (local $network i32)
        call $instance-network
        local.set $network
        ;; ipv4, result<tcp-socket, error-code> written at 16
        i32.const 0 i32.const 16 call $create-tcp-socket
        (if (i32.load8_u (i32.const 16))
          (then (return (i32.or (i32.const 0x200) (i32.load8_u (i32.const 20))))))
        (i32.load (i32.const 20))
        local.get $network
        ;; ipv4(93.184.216.34:443), padded to the ipv6 case's eleven values
        i32.const 0
        i32.const 443 i32.const 93 i32.const 184 i32.const 216 i32.const 34
        i32.const 0 i32.const 0 i32.const 0 i32.const 0 i32.const 0 i32.const 0
        ;; result<_, error-code> written at 32
        i32.const 32
        call $start-connect
        (if (i32.load8_u (i32.const 32))
          (then (return (i32.or (i32.const 0x100) (i32.load8_u (i32.const 33))))))
        i32.const 0))"#;

    pub(crate) fn socket_guest_bytes() -> Vec<u8> {
        let mut resolve = Resolve::new();
        resolve
            .push_str(
                "io.wit",
                include_str!("../../../apps/guests/modbus/wit/deps/io.wit"),
            )
            .expect("the Modbus guest I/O WIT parses");
        resolve
            .push_str(
                "sockets.wit",
                include_str!("../../../apps/guests/modbus/wit/deps/sockets.wit"),
            )
            .expect("the Modbus guest socket WIT parses");
        let package = resolve
            .push_str("guest.wit", SOCKET_GUEST_WORLD)
            .expect("the socket guest world parses");
        let world = resolve
            .select_world(&[package], Some("guest"))
            .expect("the socket guest world resolves");
        let mut module = wat::parse_str(SOCKET_GUEST_WAT).expect("encode the socket guest");
        embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8)
            .expect("embed the socket guest metadata");
        ComponentEncoder::default()
            .module(&module)
            .expect("the socket guest core module is accepted")
            .validate(true)
            .encode()
            .expect("encode the socket guest component")
    }

    /// Run the socket guest as a workload component on `engine`, through the
    /// same store template a served component gets, and return its probe code.
    async fn probe_unlisted_connect(engine: &Engine) -> u32 {
        let egress: Arc<dyn HostHandler> = Arc::new(NullServer::default());
        let workload = engine
            .initialize_workload(
                "socket-policy-test",
                wash_runtime::types::Workload {
                    namespace: "test".to_owned(),
                    name: "socket-policy-test".to_owned(),
                    annotations: HashMap::new(),
                    service: None,
                    components: vec![wash_runtime::types::Component {
                        name: "socket-guest".to_owned(),
                        bytes: socket_guest_bytes().into(),
                        ..wash_runtime::types::Component::default()
                    }],
                    host_interfaces: Vec::new(),
                    volumes: Vec::new(),
                },
            )
            .expect("initialize the socket guest workload")
            .resolve(
                None,
                &PluginBindings::new(),
                &HostRef::from_handler(&egress),
                &Meters::new(MeterKind::Off),
            )
            .await
            .expect("resolve the socket guest workload");
        let id = workload
            .components()
            .read()
            .await
            .keys()
            .next()
            .expect("the workload has its one component")
            .to_string();
        let mut store = workload
            .new_store(&id)
            .await
            .expect("build the component store");
        store.set_epoch_deadline(u64::MAX / 2);
        let instance = workload
            .instantiate_pre(&id)
            .await
            .expect("pre-link the socket guest")
            .instantiate_async(&mut store)
            .await
            .expect("instantiate the socket guest");
        let probe = instance
            .get_typed_func::<(), (u32,)>(&mut store, "probe")
            .expect("the socket guest exports probe");
        let (code,) = probe
            .call_async(&mut store, ())
            .await
            .expect("the socket guest does not trap");
        code
    }

    /// Every production builder passes the Enforce policy to guest stores.
    #[tokio::test]
    async fn every_production_engine_refuses_an_unlisted_guest_connect() {
        let cache_dir = cache_test_path();
        let engines = [
            ("build_engine", build_engine(&[]).expect("build_engine")),
            (
                "build_engine_with_host_memory",
                build_engine_with_host_memory(
                    &[],
                    default_host_memory_budgets(),
                    GuestMemoryMode::Count,
                    EgressMode::Enforce,
                )
                .expect("build_engine_with_host_memory"),
            ),
            (
                "build_engine_with_host_memory_and_compilation_cache",
                build_engine_with_host_memory_and_compilation_cache(
                    &[],
                    default_host_memory_budgets(),
                    GuestMemoryMode::Count,
                    EgressMode::Enforce,
                    &cache_dir,
                )
                .expect("build_engine_with_host_memory_and_compilation_cache"),
            ),
        ];
        let mut results = Vec::new();
        for (builder, engine) in &engines {
            results.push((*builder, probe_unlisted_connect(engine).await));
        }
        drop(engines);
        for (builder, code) in results {
            assert_eq!(
                code, 0x101,
                "{builder}: Enforce must refuse start-connect with access-denied; 0x1xx is a connect error, 0x2xx is a creation error"
            );
        }
    }

    /// Bracket a cap one page either side: the module at the cap is admitted and
    /// the module one page over is refused.
    ///
    /// Only the pooling allocator enforces a per-memory cap at all — the
    /// on-demand default admits both — so this pins the engine to the pooling
    /// strategy and to the native host-memory ceiling.
    fn assert_memory_ceiling(engine: &Engine, cap_bytes: usize) {
        assert_eq!(
            cap_bytes % PAGE,
            0,
            "a pooling memory cap is a whole page count"
        );
        let pages = cap_bytes / PAGE;

        let at_ceiling = wat::parse_str(format!("(module (memory {pages}))"))
            .expect("encode a module at the ceiling");
        Module::new(engine.inner(), &at_ceiling)
            .expect("a memory of exactly the ceiling is admitted");

        let over_ceiling = wat::parse_str(format!("(module (memory {}))", pages + 1))
            .expect("encode a module one page over the ceiling");
        assert!(Module::new(engine.inner(), &over_ceiling).is_err());
    }

    /// Pin both parts of the surviving native path: the pooling allocator is
    /// active, and `HostMemoryBudgets` supplies the platform ceiling it uses.
    #[test]
    fn the_production_engine_pools_at_the_default_platform_ceiling() {
        let engine = build_engine(&[]).expect("the production pooling engine");
        assert_memory_ceiling(&engine, MEMORY_CAP_BYTES);
        assert_eq!(engine.host_memory(), default_host_memory_budgets());
        assert_eq!(engine.total_memories(), Some(DEFAULT_CORE_INSTANCES));
        assert_eq!(
            engine.pool_usage().map(|usage| usage.core_instances.total),
            Some(u64::from(DEFAULT_CORE_INSTANCES))
        );
    }

    #[test]
    fn a_serving_engine_persists_compiled_components_in_its_declared_cache() {
        let cache_dir = cache_test_path();
        let engine = build_engine_with_host_memory_and_compilation_cache(
            &[],
            default_host_memory_budgets(),
            GuestMemoryMode::Count,
            EgressMode::Count,
            &cache_dir,
        )
        .expect("build the cached serving engine");
        let bytes = wat::parse_str("(component)").expect("encode an empty component");
        Component::new(engine.inner(), &bytes).expect("compile through the cached engine");

        assert!(
            file_count(&cache_dir) > 0,
            "compiling through the serving engine must create a persistent cache artifact"
        );
    }

    /// wamn-0h0g.17.3 made the sizing configuration, so the restored guard pins
    /// the CONFIGURED value: an engine built with a different cap pools at that
    /// cap, which is what makes the knob more than a field nobody reads.
    #[test]
    fn a_configured_memory_cap_moves_the_pooling_ceiling() {
        let cap_bytes = 64 << 20;
        assert_ne!(
            cap_bytes, MEMORY_CAP_BYTES,
            "the configured cap must differ from the default to test the override"
        );
        let budgets = host_memory_budgets(cap_bytes, 4).expect("configured native budgets");
        let engine =
            build_engine_with_host_memory(&[], budgets, GuestMemoryMode::Count, EgressMode::Count)
                .expect("a resized pooling engine");
        assert_memory_ceiling(&engine, cap_bytes);
        assert_eq!(engine.host_memory(), budgets);
        assert_eq!(engine.total_memories(), Some(4));
        assert_eq!(
            engine.pool_usage().map(|usage| usage.core_instances.total),
            Some(4)
        );
    }

    #[test]
    fn a_guest_cannot_grow_past_the_default_heap_ceiling() -> anyhow::Result<()> {
        let engine = build_engine(&[])?;
        let bytes = wat::parse_str(
            "(module (memory (export \"memory\") 1)
             (func (export \"grow\") (param i32) (result i32)
               local.get 0 memory.grow))",
        )?;
        let module = Module::new(engine.inner(), bytes)?;
        let ctx = SharedCtx::new(Ctx::builder("memory-test", "memory-test").build())
            .with_guest_memory(engine.guest_memory());
        let mut store = Store::new(engine.inner(), ctx);
        store.set_epoch_deadline(u64::MAX / 2);
        install_memory_limiter(&mut store);
        let instance = Instance::new(&mut store, &module, &[])?;
        let grow = instance.get_typed_func::<i32, i32>(&mut store, "grow")?;
        let pages = i32::try_from(MEMORY_CAP_BYTES / PAGE)?;
        assert_eq!(grow.call(&mut store, pages - 1)?, 1);
        assert_eq!(grow.call(&mut store, 1)?, -1);
        let memory = instance.get_memory(&mut store, "memory").unwrap();
        assert_eq!(memory.data_size(&store), MEMORY_CAP_BYTES);
        Ok(())
    }

    /// Invalid native budgets fail before wasmCloud or Wasmtime can interpret
    /// zero as allocator capacity.
    #[test]
    fn zero_native_budgets_are_refused() {
        assert!(host_memory_budgets(0, 1).is_err());
        assert!(host_memory_budgets(1 << 20, 0).is_err());

        let invalid = HostMemoryBudgets {
            max_guest_memory: 0,
            ..default_host_memory_budgets()
        };
        assert!(
            build_engine_with_host_memory(
                &[],
                invalid,
                GuestMemoryMode::Enforce,
                EgressMode::Count,
            )
            .is_err()
        );
    }

    #[test]
    fn residency_and_decommit_environment_knobs_are_permitted() {
        let keys = ALLOWED_POOLING_ENV.map(OsString::from);
        validate_pooling_capacity_environment(keys)
            .expect("residency and decommit knobs do not alter capacity");
    }

    #[test]
    fn capacity_and_unknown_pooling_environment_knobs_fail_closed() {
        let _error = validate_pooling_capacity_environment([
            OsString::from("PATH"),
            OsString::from("WASMTIME_POOLING"),
            OsString::from("WASMTIME_POOLING_TOTAL_CORE_INSTANCES"),
            OsString::from("WASMTIME_POOLING_MAX_MEMORY_SIZE"),
            OsString::from("WASMTIME_POOLING_UNREVIEWED"),
        ])
        .expect_err("capacity and unknown pooling knobs must be rejected");
    }
}
