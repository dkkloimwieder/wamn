//! Run one release with optional platform and device calls.
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::store::{EdgeStore, StoreClosed};
use anyhow::Context as _;
use chrono::{SecondsFormat, Utc};

use crate::app::EdgeApp;
use wamn_engine::engine::{
    MEMORY_CAP_BYTES, build_engine_with_host_memory_and_compilation_cache,
    core_instances_of_component, host_memory_budgets,
};
use wash_runtime::engine::guest_memory::GuestMemoryMode;
use wash_runtime::sockets::policy::EgressMode;

use crate::config::{ConnectionConfig, EdgeConfig};
use crate::device::{self, DeviceLoop};
use crate::operation::EdgeOperation;
use crate::pending::Pending;
use crate::release::EdgeRelease;

use crate::status::{self, Facts};

/// A started edge host.
#[derive(Debug)]
pub struct EdgeHost {
    stopping: tokio::sync::watch::Sender<bool>,
    device: Option<DeviceLoop>,
    /// Tells the platform client that the device loop publishes no more.
    device_ended: tokio::sync::oneshot::Sender<()>,
    senders: Vec<tokio::task::JoinHandle<()>>,
    /// The status socket's accept loop, and the socket file.
    status: tokio::task::JoinHandle<()>,
    status_socket: PathBuf,
    /// Resolves when the last handle of the run-state file drops.
    closed: StoreClosed,
}

impl EdgeHost {
    /// Refuse new requests and frames, let the device call in flight finish,
    /// stop the senders and wait for the store to close.
    pub async fn stop(self) -> anyhow::Result<()> {
        let Self {
            stopping,
            device,
            device_ended,
            senders,
            status,
            status_socket,
            closed,
        } = self;
        let _ = stopping.send(true);
        if let Err(error) = status.await {
            tracing::warn!(%error, "the status socket failed");
        }
        if let Err(error) = std::fs::remove_file(&status_socket) {
            tracing::warn!(%error, socket = %status_socket.display(), "the status socket file stays");
        }
        if let Some(device) = device {
            device.join().await;
        }
        // Without [platform], nothing waits for this.
        let _ = device_ended.send(());
        for sender in senders {
            sender.await?;
        }
        closed.wait().await
    }
}

/// The number of platform calls used to size the device engine's memory pool.
pub(crate) const EDGE_POOL_SIZE: NonZeroUsize = NonZeroUsize::new(4).expect("four is not zero");
/// The compile cache directory, beside the run-state file.
const COMPILE_CACHE_DIR: &str = "compile-cache";

/// Each caller uses one pool entry for each core module that it starts.
/// Each platform call starts the release components.
/// The device loop starts the release components. The pool holds
/// [`EDGE_POOL_SIZE`] platform calls and the device loop.
fn edge_engine(release: &EdgeRelease, db: &Path) -> anyhow::Result<wash_runtime::engine::Engine> {
    let mut app = 0;
    for (fact, bytes) in release.component_bodies() {
        app += core_instances_of_component(bytes)
            .with_context(|| format!("count the core modules of {}", fact.component_digest))?;
    }
    let requests = u32::try_from(EDGE_POOL_SIZE.get())?;
    let core_instances = (requests + 1) * app;
    tracing::info!(app = app, core_instances, "the edge sizes its pool");
    build_engine_with_host_memory_and_compilation_cache(
        &[],
        host_memory_budgets(MEMORY_CAP_BYTES, core_instances)?,
        GuestMemoryMode::Count,
        EgressMode::Enforce,
        &status::run_state_dir(db)?.join(COMPILE_CACHE_DIR),
    )
}

/// Load the pinned release, serve its routes, and run the device loop when
/// the configuration names a device.
pub async fn serve(mut config: EdgeConfig) -> anyhow::Result<EdgeHost> {
    let platform = config
        .platform
        .take()
        .map(|settings| settings.prepare(&config.target))
        .transpose()?;
    let mut release = EdgeRelease::load(
        &config.release.dir,
        &config.release.digest,
        config.target.release_target(),
    )
    .await
    .context("load the release bundle")?;
    if platform.is_none() {
        crate::topic::require_platform(release.components())?;
    }
    if let Some(role) = platform
        .as_ref()
        .and_then(crate::platform::Connection::role)
        && !release.grants().has_role(role)
    {
        tracing::error!(role, "platform.role is missing from grants.json");
    }
    let scopes = Arc::new(wamn_engine::invocation_scope::InvocationScopes::default());
    let engine = Arc::new(edge_engine(&release, &config.store.db).context("build the engine")?);
    let store = EdgeStore::open(&config.store.db)
        .await
        .context("open the run-state file")?;
    let closed = store.closed();
    let loop_settings = if let Some(device) = &config.device {
        let Some(ConnectionConfig::Serial(serial)) = config.connection.remove(&device.connection)
        else {
            anyhow::bail!("invalid serial connection {}", device.connection);
        };
        Some((device, serial))
    } else {
        None
    };
    let save_topics = platform
        .as_ref()
        .is_some_and(|platform| platform.store_and_forward().is_some());
    let pending = Pending::new(
        store.clone(),
        &config.store,
        &config.connection,
        save_topics,
    )
    .await?;
    let connections = Arc::new(crate::connection::Connections::new(
        release.release(),
        config.connection,
        config
            .device
            .as_ref()
            .map(|device| device.connection.as_str()),
        Arc::clone(&scopes),
        Arc::clone(&pending),
    )?);
    let started_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let status_socket = status::socket_path(&config.store.db)?;
    let status_listener = status::bind(&status_socket)?;
    let platform = match platform {
        Some(connection) => Some(connection.connect().await?),
        None => None,
    };
    let topics = platform
        .as_ref()
        .map(crate::platform::Connected::publisher)
        .map(|publisher| {
            Arc::new(crate::topic::Topics::new(
                publisher,
                save_topics.then(|| Arc::clone(&pending)),
                Arc::clone(&scopes),
            ))
        });
    let logger = Arc::new(wamn_plugin::log::Logger::edge(
        Arc::clone(&scopes),
        release.release().target().project_env_key.triple(),
    ));
    let app = EdgeApp::load(
        Arc::clone(&engine),
        &mut release,
        logger,
        Arc::clone(&connections),
        topics,
    )
    .await
    .context("load the release application")?;

    let release = Arc::new(release);
    let app = Arc::new(app);
    let operation = Arc::new(EdgeOperation::new(
        Arc::clone(&release),
        app,
        store,
        config.target.org,
        engine.host_memory().default_heap_memory,
    ));

    let (stopping, stopped) = tokio::sync::watch::channel(false);
    let device = match loop_settings {
        Some((device, serial)) => Some(
            device::start(
                device,
                &serial,
                &release,
                Arc::clone(&operation),
                stopped.clone(),
            )
            .context("start the device loop")?,
        ),
        None => None,
    };
    let mut senders = connections.start(&stopped);
    let (device_ended, ended) = tokio::sync::oneshot::channel();
    let platform = platform.map(|connection| {
        let (state, task) = connection.start(stopped, ended, operation, Arc::clone(&pending));
        senders.push(task);
        state
    });
    let status = status::start(
        status_listener,
        Facts {
            platform,
            started_at,
            device: device.as_ref().map(DeviceLoop::status_counters),
            pending,
        },
        stopping.subscribe(),
    );
    tracing::info!(
        bundle_digest = %release.bundle_digest(),
        status_socket = %status_socket.display(),
        device = config.device.is_some(),
        "wamn-edge serves its release"
    );
    Ok(EdgeHost {
        stopping,
        device,
        device_ended,
        senders,
        status,
        status_socket,
        closed,
    })
}
