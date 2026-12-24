//! SQL identity and transaction authority for one invocation scope.

use std::{any::Any, sync::Arc};

use crate::scope_registry::{Authority, validate_context, validate_identity};
use wamn_app::app_config::AppConfig;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_connection::connection::ConnectionInvocation;
use wamn_connection::invocation::{ReleaseContext, Scope};
use wamn_engine::invocation_scope::{InvocationScopes, ScopeLifetime};
use wamn_engine::invocation_trace::InvocationTrace;
use wamn_postgres::SessionIdentity;

/// An admitted call retains this owner through commit, replay and result signing.
#[derive(Debug)]
pub struct AuthorizedInvocation {
    lifetime: ScopeLifetime,
    pub caller: Option<AuthenticatedCaller>,
}

/// Released facts needed to admit one call, shared by native and guest entries.
#[derive(Debug)]
pub struct InvocationRequest<'a> {
    pub scope: String,
    pub identity: SessionIdentity,
    /// The deployed application, absent for a platform call.
    pub app: Option<Arc<AppConfig>>,
    pub context: Option<Arc<ReleaseContext>>,
    pub caller: Option<AuthenticatedCaller>,
    pub registered_operation: Option<&'a wamn_package::registered_operation::RegisteredOperation>,
    pub workflow_run: Option<String>,
    pub depth: u32,
    pub invocation: Option<ConnectionInvocation>,
    pub read: bool,
}

impl AuthorizedInvocation {
    /// Install both authority records for the caller admitted by authentication.
    pub fn enter(
        scopes: &Arc<InvocationScopes>,
        request: InvocationRequest<'_>,
    ) -> anyhow::Result<Arc<Self>> {
        let InvocationRequest {
            scope,
            identity,
            app,
            context,
            caller,
            registered_operation,
            workflow_run,
            depth,
            invocation,
            read,
        } = request;
        wamn_app::native_routes::authorize_registered_operation(
            caller.as_ref(),
            registered_operation,
        )?;
        validate_identity(&identity)?;
        if let Some(context) = &context {
            validate_context(&identity, context)?;
        }
        let principal = identity.user_id;
        let mut authorities: Vec<Box<dyn Any + Send + Sync>> = vec![Box::new(Authority {
            identity,
            app,
            workflow_run,
            depth,
            read,
            ..Authority::default()
        })];
        if context.is_some() || invocation.is_some() {
            authorities.push(Box::new(Scope {
                principal,
                context,
                invocation,
            }));
        }
        let lifetime = scopes.enter(scope, authorities, InvocationTrace::capture())?;
        Ok(Arc::new(Self { lifetime, caller }))
    }

    pub fn id(&self) -> &str {
        self.lifetime.id()
    }
}

/// Read the deployment selected by the host for this scope.
pub fn context(scopes: &InvocationScopes, scope: &str) -> anyhow::Result<Arc<ReleaseContext>> {
    use anyhow::Context as _;
    scopes
        .read::<Scope, _>(scope, |record| record.context.as_ref().map(Arc::clone))
        .context("scope was revoked")?
        .context("scope has no release authority")
}

/// Read the host-attested invocation while its scope remains active.
pub fn invocation(scopes: &InvocationScopes, scope: &str) -> Option<ConnectionInvocation> {
    scopes
        .read::<Scope, _>(scope, |record| record.invocation.clone())
        .flatten()
}
