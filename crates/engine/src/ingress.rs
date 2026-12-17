//! Host identity interface for the separate HTTP route component.

use std::collections::HashSet;
use std::sync::Arc;

use wamn_app::app_config::AppConfig;
use wamn_app::ingress::{
    self, AuthRejection, AuthenticatedCaller, Header, RouteAuthenticator, RoutePolicy,
    RouteProvider, SignatureObservation, authentication_unavailable,
};
use wash_runtime::engine::ctx::{ActiveCtx, SharedCtx, extract_active_ctx};
use wash_runtime::engine::workload::WorkloadItem;
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::wasmtime::component::{Accessor, Resource};
use wash_runtime::wit::{WitInterface, WitWorld};

use crate::route_bindings::wamn::ingress::routing;

pub const INGRESS_ID: &str = "wamn-ingress";

mod failure;
pub use failure::ObservedOperation;

/// The guest's caller resource owns the authenticated caller and any signed request event.
#[derive(Debug)]
pub struct CallerResource {
    pub caller: AuthenticatedCaller,
    event: Option<InboundRequest>,
}

/// Whether the host refused the request, ingress chose a response, or neither finished.
#[derive(Clone, Copy, Debug)]
pub enum RequestState {
    Unfinished,
    Refused(u16),
    Responded(u16),
}

/// Request data retained according to authentication and the connection's payload setting.
pub enum RequestBody {
    Unauthenticated,
    Length(usize),
    Complete(Vec<u8>),
}

impl std::fmt::Debug for RequestBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthenticated => f.write_str("Unauthenticated"),
            Self::Length(size) => f.debug_tuple("Length").field(size).finish(),
            Self::Complete(bytes) => f.debug_tuple("Complete").field(&bytes.len()).finish(),
        }
    }
}

/// Drop writes the request's one event with all context captured before the operation replaces the component ID.
#[derive(Debug)]
pub struct InboundRequest {
    pub started: tokio::time::Instant,
    pub trace: crate::invocation_trace::InvocationTrace,
    pub routes: Arc<dyn RouteProvider>,
    pub attachment_id: wamn_package::canonical_name::CanonicalName,
    pub app: Option<Arc<AppConfig>>,
    pub workload: Arc<str>,
    pub headers: Vec<Header>,
    pub body: RequestBody,
    pub observed: SignatureObservation,
    pub principal: Option<String>,
    pub operation_failure: Option<&'static str>,
    pub state: RequestState,
    pub write: fn(&InboundRequest),
}

impl Drop for InboundRequest {
    fn drop(&mut self) {
        self.trace.in_scope(|| (self.write)(self));
    }
}

/// Authoritative HTTP route supply for the ingress adapter.
pub struct IngressRouting {
    scopes: Arc<crate::invocation_scope::InvocationScopes>,
    write: fn(&InboundRequest),
    authenticator: Option<Arc<dyn RouteAuthenticator>>,
}
impl std::fmt::Debug for IngressRouting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IngressRouting").finish_non_exhaustive()
    }
}
impl IngressRouting {
    pub fn new(
        scopes: Arc<crate::invocation_scope::InvocationScopes>,
        write: fn(&InboundRequest),
    ) -> Self {
        Self {
            scopes,
            write,
            authenticator: None,
        }
    }
    /// Read the application facts retained for the bound ingress component.
    pub fn app_config(&self, component_id: &str) -> Option<Arc<AppConfig>> {
        crate::app::bound_app_config(&self.scopes, component_id)
    }

    /// Set the host's admission and authentication mechanism.
    #[must_use]
    pub fn with_authenticator(mut self, authenticator: Arc<dyn RouteAuthenticator>) -> Self {
        self.authenticator = Some(authenticator);
        self
    }

    /// Apply a host-resolved policy, including a fixed native host route.
    pub async fn authenticate_policy(
        &self,
        target: &wamn_registry::ProjectEnvKey,
        attachment_id: &wamn_package::canonical_name::CanonicalName,
        route: RoutePolicy<'_>,
        headers: &[Header],
        body: &[u8],
    ) -> Result<Option<AuthenticatedCaller>, AuthRejection> {
        ingress::authenticate_policy(
            self.authenticator.as_deref(),
            target,
            attachment_id,
            route,
            headers,
            body,
            &mut SignatureObservation::default(),
        )
        .await
    }
}

#[async_trait::async_trait]
impl HostPlugin for IngressRouting {
    fn id(&self) -> &'static str {
        INGRESS_ID
    }

    fn world(&self) -> WitWorld {
        WitWorld {
            imports: HashSet::from([WitInterface::from("wamn:ingress/routing@0.1.0")]),
            exports: HashSet::new(),
        }
    }

    async fn on_workload_unbind(&self, workload: &str, _: WitInterfaces<'_>) -> anyhow::Result<()> {
        self.scopes.revoke_workload(workload);
        Ok(())
    }

    /// `world` only decides whether this callback fires; the linker entry is made
    /// here or the guest's import resolves to nothing.
    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        interfaces: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        if !interfaces.contains("wamn", "ingress", &["routing"]) {
            return Ok(());
        }
        if let Some(app) = crate::app::bind_app_config(&self.scopes, item)? {
            let routes = crate::app::WorkloadRoutes::read(&item.local_resources().config, app)?;
            self.scopes.bind_routes(item.id(), Arc::new(routes));
        }
        add_to_linker(item.linker()?)?;
        Ok(())
    }
}

/// Link the routing import. A store without this plugin traps on each call.
pub fn add_to_linker(
    linker: &mut wash_runtime::wasmtime::component::Linker<SharedCtx>,
) -> wash_runtime::wasmtime::Result<()> {
    routing::add_to_linker::<_, SharedCtx>(linker, extract_active_ctx)
}

fn plugin_of(ctx: &ActiveCtx<'_>) -> wash_runtime::wasmtime::Result<Arc<IngressRouting>> {
    ctx.try_get_plugin::<IngressRouting>(INGRESS_ID)
}

impl<T: 'static + Send> routing::HostWithStore<T> for SharedCtx {
    fn lookup(
        accessor: &Accessor<T, Self>,
        method: String,
        path: String,
    ) -> impl Future<Output = wash_runtime::wasmtime::Result<Result<Option<String>, ()>>> {
        std::future::ready(accessor.with(|mut access| {
            let ctx = access.get();
            let Some(routes) = plugin_of(&ctx)?.scopes.routes(&ctx.component_id) else {
                return Ok(Err(()));
            };
            Ok(Ok(routes
                .lookup(&method, &path)
                .map(serde_json::to_string)
                .transpose()?))
        }))
    }

    async fn authenticate(
        accessor: &Accessor<T, Self>,
        attachment_id: String,
        headers: Vec<routing::Header>,
        body: Vec<u8>,
    ) -> wash_runtime::wasmtime::Result<
        Result<Option<Resource<CallerResource>>, routing::AuthRejection>,
    > {
        let started = tokio::time::Instant::now();
        let Ok(attachment_id) =
            attachment_id.parse::<wamn_package::canonical_name::CanonicalName>()
        else {
            return Ok(Err(authentication_unavailable().into()));
        };
        let mut headers: Vec<_> = headers
            .into_iter()
            .map(|routing::Header { name, value }| Header { name, value })
            .collect();
        let (plugin, release, trace) = accessor.with(|mut access| {
            let ctx = access.get();
            let trace = crate::invocation_trace::request_trace(&headers);
            let plugin = plugin_of(&ctx)?;
            let release = plugin.scopes.routes(&ctx.component_id);
            if release.is_some() {
                let lifetime = plugin
                    .scopes
                    .enter_trace(ctx.id.to_string(), trace.clone())
                    .map_err(|error| wash_runtime::wasmtime::Error::msg(error.to_string()))?;
                ctx.table.push(lifetime)?;
            }
            Ok::<_, wash_runtime::wasmtime::Error>((plugin, release, trace))
        })?;

        let Some(release) = release else {
            return Ok(Err(authentication_unavailable().into()));
        };
        let Some(route) = release.route(&attachment_id) else {
            return Ok(Err(authentication_unavailable().into()));
        };
        let mut event = matches!(
            route.policy,
            wamn_package::AttachmentAuthPolicy::Signature { .. }
        )
        .then(|| {
            accessor.with(|mut access| {
                let ctx = access.get();
                InboundRequest {
                    started,
                    trace: trace.clone(),
                    routes: Arc::clone(&release),
                    attachment_id: attachment_id.clone(),
                    app: plugin.app_config(&ctx.component_id),
                    workload: Arc::clone(&ctx.workload_id),
                    headers: std::mem::take(&mut headers),
                    body: RequestBody::Unauthenticated,
                    observed: SignatureObservation::default(),
                    principal: None,
                    operation_failure: None,
                    state: RequestState::Unfinished,
                    write: plugin.write,
                }
            })
        });
        trace
            .run(async {
                let mut unused = SignatureObservation::default();
                let (headers, observed) = match &mut event {
                    Some(event) => (&event.headers, &mut event.observed),
                    None => (&headers, &mut unused),
                };
                let caller = match ingress::authenticate_policy(
                    plugin.authenticator.as_deref(),
                    release.target(),
                    &attachment_id,
                    route,
                    headers,
                    &body,
                    observed,
                )
                .await
                {
                    Ok(Some(caller)) => caller,
                    Ok(None) => return Ok(Ok(None)),
                    Err(rejection) => {
                        if let Some(event) = &mut event {
                            event.state = RequestState::Refused(rejection.status);
                        }
                        return Ok(Err(rejection.into()));
                    }
                };
                if let Some(event) = &mut event {
                    event.principal = Some(caller.principal_id().to_string());
                    event.body = if event
                        .observed
                        .connection
                        .as_ref()
                        .is_some_and(|c| c.log_payload)
                    {
                        RequestBody::Complete(body)
                    } else {
                        RequestBody::Length(body.len())
                    };
                }
                accessor.with(|mut access| {
                    Ok(Ok(Some(
                        access.get().table.push(CallerResource { caller, event })?,
                    )))
                })
            })
            .await
    }

    fn finish(
        accessor: &Accessor<T, Self>,
        caller: Resource<CallerResource>,
        status: u16,
    ) -> impl Future<Output = wash_runtime::wasmtime::Result<()>> {
        accessor.with(|mut access| {
            if let Ok(resource) = access.get().table.delete(caller)
                && let Some(mut event) = resource.event
            {
                event.state = RequestState::Responded(status);
            }
        });
        std::future::ready(Ok(()))
    }
}

impl routing::Host for ActiveCtx<'_> {}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "`routing::HostAuthenticatedCaller` is generated by wit-bindgen and declares \
              `async fn`; dropping a caller awaits nothing but still has to match it"
)]
impl routing::HostAuthenticatedCaller for ActiveCtx<'_> {
    async fn drop(
        &mut self,
        caller: Resource<CallerResource>,
    ) -> wash_runtime::wasmtime::Result<()> {
        self.table.delete(caller)?;
        Ok(())
    }
}

impl From<AuthRejection> for routing::AuthRejection {
    fn from(AuthRejection { status, code }: AuthRejection) -> Self {
        Self { status, code }
    }
}
