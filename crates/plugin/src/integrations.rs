//! Connection checks for integration sibling components.

use anyhow::Context as _;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};
use wamn_authentication::authorization::Authorization;
use wamn_connection::connection_facts::ConnectionFacts;
use wamn_connection::connection_memory::ConnectionStatus;
use wash_runtime::engine::ctx::{ActiveCtx, SharedCtx};
use wash_runtime::engine::workload::{ResolvedWorkload, WorkloadItem};
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::wit::{WitInterface, WitWorld};

const ID: &str = "wamn-integration-bound";
// The runtime restores the original plugin under ID after binding each component.
const STATE_ID: &str = "wamn-integration-bound-state";
const BOUND: &str = "wamn:integration/bound@0.1.0";
pub const INTEGRATION_CONFIG: &str = "wamn.integration";

mod bindings {
    wash_runtime::wasmtime::component::bindgen!({
        path: "../../wit/wamn-integration",
        inline: "package wamn:integration-host; world host { import wamn:integration/bound@0.1.0; }",
        world: "wamn:integration-host/host",
        imports: { default: async | trappable },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}
use bindings::wamn::integration::bound;

#[derive(Debug)]
struct State {
    workload: String,
    id: uuid::Uuid,
    bound: OnceLock<Arc<ConnectionFacts>>,
}

#[async_trait::async_trait]
impl HostPlugin for State {
    fn id(&self) -> &'static str {
        STATE_ID
    }
    fn world(&self) -> WitWorld {
        world()
    }
}
fn world() -> WitWorld {
    WitWorld {
        imports: HashSet::from([WitInterface::from(BOUND)]),
        exports: HashSet::new(),
    }
}

/// Host plugin for a sibling with its own connection ID.
#[derive(Debug)]
pub struct IntegrationBound {
    cache: Arc<Authorization>,
    states: RwLock<HashMap<String, Arc<State>>>,
}
impl IntegrationBound {
    pub fn new(cache: Arc<Authorization>) -> Self {
        Self {
            cache,
            states: RwLock::default(),
        }
    }
}
#[async_trait::async_trait]
impl HostPlugin for IntegrationBound {
    fn id(&self) -> &'static str {
        ID
    }
    fn world(&self) -> WitWorld {
        world()
    }
    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        _: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        let id: uuid::Uuid = item
            .local_resources()
            .config
            .get(INTEGRATION_CONFIG)
            .context("integration sibling has no wamn.integration")?
            .parse()?;
        let WorkloadItem::Component(component) = &*item else {
            anyhow::bail!("integration must be a sibling component");
        };
        let state = Arc::new(State {
            workload: component.workload_id().to_owned(),
            id,
            bound: OnceLock::new(),
        });
        self.states
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(component.id().to_owned(), Arc::clone(&state));
        item.add_plugin(STATE_ID, state);
        bound::add_to_linker::<_, SharedCtx>(
            item.linker()?,
            wash_runtime::engine::ctx::extract_active_ctx,
        )?;
        Ok(())
    }
    async fn on_workload_resolved(
        &self,
        _workload: &ResolvedWorkload,
        component_id: &str,
    ) -> anyhow::Result<()> {
        let state = self
            .states
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(component_id)
            .map(Arc::clone)
            .context("integration state missing")?;
        let facts = Arc::clone(&self.cache).integration(&state.workload, &state.id)?;
        state
            .bound
            .set(facts)
            .map_err(|_| anyhow::anyhow!("integration already resolved"))?;
        Ok(())
    }
    async fn on_workload_unbind(&self, workload: &str, _: WitInterfaces<'_>) -> anyhow::Result<()> {
        self.states
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, state| state.workload != workload);
        Ok(())
    }
}
impl bound::Host for ActiveCtx<'_> {
    async fn authority(&mut self) -> wash_runtime::wasmtime::Result<String> {
        let state = self.try_get_plugin::<State>(STATE_ID)?;
        let bound = state
            .bound
            .get()
            .ok_or_else(|| wash_runtime::wasmtime::Error::msg("integration unresolved"))?;
        let answer = bound
            .answer(&state.id)
            .await
            .map_err(|error| wash_runtime::wasmtime::Error::msg(error.to_string()))?
            .ok_or_else(|| wash_runtime::wasmtime::Error::msg("connection unavailable"))?;
        if answer.fact.status != ConnectionStatus::Active {
            return Err(wash_runtime::wasmtime::Error::msg("connection disabled"));
        }
        answer
            .fact
            .authority
            .clone()
            .ok_or_else(|| wash_runtime::wasmtime::Error::msg("integration authority absent"))
    }
    async fn begin(&mut self) -> wash_runtime::wasmtime::Result<Result<(), String>> {
        let state = self.try_get_plugin::<State>(STATE_ID)?;
        let result = async {
            let bound = state.bound.get().context("integration unresolved")?;
            let answer = bound
                .answer(&state.id)
                .await?
                .context("connection unavailable")?;
            anyhow::ensure!(
                answer.fact.status == ConnectionStatus::Active,
                "connection disabled"
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        match result {
            Ok(()) => Ok(Ok(())),
            Err(error) => {
                tracing::warn!(connection = %state.id, error = %error, "integration begin refused");
                Ok(Err("connection unavailable".into()))
            }
        }
    }
}
#[cfg(test)]
pub(super) async fn begin_fixture(
    facts: &Arc<ConnectionFacts>,
    id: uuid::Uuid,
) -> anyhow::Result<Result<(), String>> {
    use wash_runtime::engine::ctx::{Ctx, extract_active_ctx};

    let mut shared = SharedCtx::new(
        Ctx::builder("fixture", "integration")
            .with_plugins(HashMap::from([(
                STATE_ID,
                Arc::new(State {
                    workload: "fixture".to_owned(),
                    id,
                    bound: OnceLock::from(Arc::clone(facts)),
                }) as Arc<dyn HostPlugin + Send + Sync>,
            )]))
            .build(),
    );
    bound::Host::begin(&mut extract_active_ctx(&mut shared))
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))
}

#[cfg(test)]
mod tests;
