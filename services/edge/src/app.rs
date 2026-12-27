//! The loaded application of the edge release.
//!
//! The edge carries one release, so the application loads once at start and
//! serves every call.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::native_operation::native_workload::{NativeApp, NativeWorkloadSpec, load_native_app};
use wamn_engine::operation::next_scope;
use wash_runtime::engine::Engine;
use wash_runtime::observability::{MeterKind, Meters};
use wash_runtime::plugin::HostPlugin;

use crate::policy::{EDGE_POLICY_ID, EdgePolicy};
use crate::release::EdgeRelease;

/// The one native application of the edge release.
#[derive(Debug)]
pub struct EdgeApp {
    pub(crate) native: Arc<NativeApp>,
}

impl EdgeApp {
    /// Load every component of `release` under a new [`EdgePolicy`].
    pub async fn load(
        engine: Arc<Engine>,
        release: &mut EdgeRelease,
        logger: Arc<wamn_plugin::log::Logger>,
        connections: Arc<crate::connection::Connections>,
        topics: Option<Arc<crate::topic::Topics>>,
    ) -> anyhow::Result<Self> {
        let policy = Arc::new(EdgePolicy::new(release.components())?);
        let world = policy.world();
        let host_interfaces = world
            .imports
            .into_iter()
            .chain(world.exports)
            .chain(logger.world().imports)
            .chain(connections.world().imports)
            .chain(topics.iter().flat_map(|topics| topics.world().imports))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let mut plugins: HashMap<&'static str, Arc<dyn HostPlugin>> = HashMap::from([
            (EDGE_POLICY_ID, Arc::clone(&policy) as Arc<dyn HostPlugin>),
            (connections.id(), connections as Arc<dyn HostPlugin>),
            (logger.id(), logger as Arc<dyn HostPlugin>),
        ]);
        if let Some(topics) = topics {
            plugins.insert(topics.id(), topics);
        }
        let target = release.release().target();
        let app = load_native_app(
            engine,
            NativeWorkloadSpec {
                id: next_scope("wamn-edge-app").into(),
                namespace: target.project_env_key.to_string(),
                name: target.env.to_string(),
                components: release.take_native_components(),
                host_interfaces,
            },
            policy,
            &plugins,
            &Meters::new(MeterKind::Duration),
        )
        .await?;
        Ok(Self { native: app })
    }
}
