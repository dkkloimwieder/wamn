//! Blob storage resolves bindings under the shared invocation authority.

use std::collections::HashSet;
use std::sync::Arc;
use wamn_authority::effect_span;
use wamn_authority::effect_span::{EffectIdentity, record_graph};
use wamn_blobstore::binding::BindingError;
use wamn_blobstore::client::ObjectStorage;
use wamn_blobstore::store::BoundContainer;
use wamn_engine::invocation_scope::InvocationScopes;
use wamn_package::ComponentConnectionType;
use wash_runtime::engine::ctx::{SharedCtx, extract_active_ctx};
use wash_runtime::engine::workload::WorkloadItem;
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::wasmtime::component::Linker;
use wash_runtime::wit::{WitInterface, WitWorld};

/// The host registration for wasmcloud:blobstore.
pub const WAMN_BLOBSTORE_ID: &str = "wamn-blobstore";

use event::Failure;
use wamn_connection::connection::ConnectionInvocation;

mod bindings;
mod drain;
pub(crate) mod event;
pub mod file_route;
mod host;
pub(crate) mod result_signing;
#[cfg(test)]
mod tests;
mod wit_error;

#[doc(inline)]
pub use crate::file_catalog::lookup_metadata;

/// The WAMN blobstore host service.
pub struct WamnBlobstore {
    scopes: Arc<InvocationScopes>,
    storage: Arc<ObjectStorage>,
}

impl std::fmt::Debug for WamnBlobstore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The vault is never rendered.
        formatter
            .debug_struct("WamnBlobstore")
            .finish_non_exhaustive()
    }
}

impl WamnBlobstore {
    /// Build the plugin with the host's invocation scopes and storage implementation.
    pub fn new(scopes: Arc<InvocationScopes>, storage: Arc<ObjectStorage>) -> Self {
        Self { scopes, storage }
    }

    /// Read signing and effect authority from the invocation record.
    pub fn invocation(&self, component_id: &str) -> Option<ConnectionInvocation> {
        crate::invocation::invocation(&self.scopes, component_id)
    }

    pub(super) fn identify(&self, component_id: &str, call: &mut event::Event) {
        call.caller = crate::call_event::CallContext::new(&self.scopes, component_id);
    }

    pub(super) async fn open(
        &self,
        component_id: &str,
        alias: &wamn_package::canonical_name::CanonicalName,
        call: &mut event::Event,
    ) -> Result<Arc<BoundContainer>, BindingError> {
        let resolve = async {
            let (context, id, read_only) = declaration(&call.caller, &mut call.binding, alias)?;
            wamn_blobstore::observation::observe(
                &call.progress,
                self.storage.container(&context.connections, id, read_only),
            )
            .await
            .map_err(|source| ResolutionError {
                failure: Failure::refused(&call.state(), Failure::Unavailable),
                source,
            })
        }
        .await;
        call.resolved(resolve.as_ref().err().map(|error| error.failure));
        resolve.map_err(|ResolutionError { source: error, .. }| {
            tracing::debug!(%error, component_id, %alias, "blobstore authority refused");
            BindingError::unauthorized()
        })
    }
}

struct ResolutionError {
    failure: Failure,
    source: anyhow::Error,
}

// The declaration supplies identity even when a refusal precedes the live check.
fn declaration<'a>(
    caller: &'a crate::call_event::CallContext,
    details: &mut Arc<event::Binding>,
    alias: &wamn_package::canonical_name::CanonicalName,
) -> Result<
    (
        &'a wamn_connection::invocation::ReleaseContext,
        uuid::Uuid,
        bool,
    ),
    ResolutionError,
> {
    *details = Arc::new(event::Binding {
        alias: alias.to_string(),
        ..Default::default()
    });
    let denied = || ResolutionError {
        failure: Failure::AuthorityDenied,
        source: anyhow::anyhow!("invalid invocation authority"),
    };
    let context = caller.context.as_deref().ok_or_else(denied)?;
    let invocation = caller.invocation.as_ref().ok_or_else(denied)?;
    let component = invocation
        .authorized_component_name(&context.release)
        .ok_or_else(denied)?;
    let binding = wamn_app::app_config::binding(&context.release, component, alias.as_str())
        .ok_or_else(|| ResolutionError {
            failure: Failure::Unbound,
            source: anyhow::anyhow!("no declared blobstore binding"),
        })?;
    if binding.interface != ComponentConnectionType::Blobstore.import_package() {
        return Err(ResolutionError {
            failure: Failure::Incompatible,
            source: anyhow::anyhow!("incompatible blobstore binding"),
        });
    }
    let details = Arc::make_mut(details);
    details.integration = Some(binding.integration_type.as_str().to_owned());
    let id = binding
        .connection_id
        .parse()
        .map_err(|error| ResolutionError {
            failure: Failure::Unavailable,
            source: anyhow::Error::from(error),
        })?;
    details.id = Some(id);
    let read_only = binding
        .mode
        .read_only(&invocation.package_id, &binding.name)
        .ok_or_else(|| ResolutionError {
            failure: Failure::Incompatible,
            source: anyhow::anyhow!("no connection mode"),
        })?;
    Ok((context, id, read_only))
}

pub(super) fn blobstore_span(
    plugin: &WamnBlobstore,
    component_id: &str,
    operation: &'static str,
) -> tracing::Span {
    let make_span = |identity: Option<&wamn_postgres::SessionIdentity>| {
        effect_span!(
            "wamn.blobstore",
            EffectIdentity {
                project_env_key: identity
                    .as_ref()
                    .and_then(|identity| identity.project_env_key.as_ref()),
                project: identity
                    .as_ref()
                    .and_then(|identity| identity
                        .project
                        .as_ref()
                        .map(wamn_registry::ProjectId::as_str))
                    .unwrap_or(""),
                component: component_id,
            },
            None,
            effect.operation = operation,
        )
    };
    let span = plugin
        .scopes
        .read::<crate::scope_registry::Authority, _>(component_id, |record| {
            make_span(Some(&record.identity))
        })
        .unwrap_or_else(|| make_span(None));
    let invocation = plugin.invocation(component_id);
    record_graph(
        &span,
        invocation
            .as_ref()
            .map(wamn_connection::connection::ConnectionInvocation::effect_graph),
    );
    span
}

#[async_trait::async_trait]
impl HostPlugin for WamnBlobstore {
    fn id(&self) -> &'static str {
        WAMN_BLOBSTORE_ID
    }

    fn world(&self) -> WitWorld {
        WitWorld {
            imports: ComponentConnectionType::Blobstore
                .interfaces()
                .map(WitInterface::from)
                .collect(),
            exports: HashSet::new(),
        }
    }
    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        interfaces: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        let (namespace, package) = ComponentConnectionType::Blobstore
            .import_package()
            .split_once(':')
            .expect("host WIT package names have a namespace");
        if interfaces.contains(namespace, package, &[]) {
            add_to_linker(item.linker()?)?;
        }
        Ok(())
    }
}

/// Wire the blobstore host functions into a linker.
pub fn add_to_linker(linker: &mut Linker<SharedCtx>) -> wash_runtime::wasmtime::Result<()> {
    bindings::wasmcloud::blobstore::types::add_to_linker::<SharedCtx, SharedCtx>(
        linker,
        extract_active_ctx,
    )?;
    bindings::wasmcloud::blobstore::container::add_to_linker::<SharedCtx, SharedCtx>(
        linker,
        extract_active_ctx,
    )?;
    bindings::wasmcloud::blobstore::blobstore::add_to_linker::<SharedCtx, SharedCtx>(
        linker,
        extract_active_ctx,
    )
}
