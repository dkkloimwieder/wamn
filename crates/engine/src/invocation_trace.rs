//! Restore host-captured tracing context when native dispatch polls host callbacks.
//!
//! This carrier exposes no guest interface or configuration. Its scope keys
//! identify existing host invocations; a trace supplies no authorization.

use tracing::{Instrument as _, instrument::WithSubscriber as _};
use wamn_app::ingress::Header;
use wash_runtime::engine::ctx::ActiveCtx;

struct Headers<'a>(&'a [Header]);

impl opentelemetry::propagation::Extractor for Headers<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(key))
            .map(|header| header.value.as_str())
    }
    fn keys(&self) -> Vec<&str> {
        self.0.iter().map(|header| header.name.as_str()).collect()
    }
}

fn remote_context(headers: &[Header]) -> opentelemetry::Context {
    opentelemetry::global::get_text_map_propagator(|propagator| {
        propagator.extract(&Headers(headers))
    })
}

/// Create the span of one message under the trace context that its headers carry.
///
/// Missing, invalid or repeated trace headers leave the span under its local parent.
pub fn message_span(headers: &[Header], create: impl FnOnce() -> tracing::Span) -> tracing::Span {
    use opentelemetry::trace::TraceContextExt as _;
    use tracing_opentelemetry::OpenTelemetrySpanExt as _;
    let repeated = |name: &str| {
        let named = |header: &&Header| header.name.eq_ignore_ascii_case(name);
        headers.iter().filter(named).count() > 1
    };
    if repeated("traceparent") || repeated("tracestate") {
        return create();
    }
    let parent = remote_context(headers);
    if !parent.span().span_context().is_valid() {
        return create();
    }
    // The subscriber creates no span below a local span that the sampler refused.
    // The message has its own trace, so the span starts from the remote context.
    let _active = parent.clone().attach();
    let span = create();
    let _ = span.set_parent(parent);
    span
}

/// Capture incoming HTTP trace fields at the authentication import boundary.
pub fn request_trace(headers: &[Header]) -> InvocationTrace {
    use tracing_opentelemetry::OpenTelemetrySpanExt as _;
    // The runtime's HTTP span already carries the remote parent. Only use
    // the headers directly if the callback did not inherit a tracing span.
    let has_local_parent = !tracing::Span::current().is_disabled();
    let span = tracing::info_span!("wamn.operation.http");
    if !has_local_parent && !span.is_disabled() {
        let _ = span.set_parent(remote_context(headers));
    }
    span.in_scope(InvocationTrace::capture)
}

/// One invocation's tracing span and the subscriber that owns it.
#[derive(Clone, Debug)]
pub struct InvocationTrace {
    span: tracing::Span,
    dispatcher: tracing::Dispatch,
}

impl InvocationTrace {
    /// Capture the tracing context at a host invocation boundary.
    #[must_use]
    pub fn capture() -> Self {
        Self {
            span: tracing::Span::current(),
            dispatcher: tracing::dispatcher::get_default(Clone::clone),
        }
    }

    /// Restore this context for one synchronous host callback.
    pub fn in_scope<R>(&self, call: impl FnOnce() -> R) -> R {
        tracing::dispatcher::with_default(&self.dispatcher, || self.span.in_scope(call))
    }

    /// Restore this context only while the host callback future is polled.
    pub async fn run<F: Future>(self, future: F) -> F::Output {
        future
            .instrument(self.span)
            .with_subscriber(self.dispatcher)
            .await
    }
}

/// Read the Store request trace before the component invocation trace.
#[must_use]
pub fn invocation_trace(active: &mut ActiveCtx<'_>) -> InvocationTrace {
    use crate::invocation_scope::{INVOCATION_SCOPES_ID, InvocationScopes};
    active
        .ctx
        .try_get_plugin::<InvocationScopes>(INVOCATION_SCOPES_ID)
        .ok()
        .and_then(|scopes| {
            scopes
                .trace(&active.ctx.id)
                .or_else(|| scopes.trace(&active.ctx.component_id))
        })
        .unwrap_or_else(InvocationTrace::capture)
}
