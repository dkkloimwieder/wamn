//! The publish call of `wamn:topic`.

use std::sync::LazyLock;

use opentelemetry::metrics::Histogram;
use tokio::time::Instant;
use tracing::Instrument as _;
use wamn_authority::EffectOutcome;
use wamn_authority::effect_span::{
    EFFECT_OPERATION, EffectIdentity, EffectOutcomeGuard, EffectRun, effect_span, record_effect_ms,
    record_graph,
};
use wamn_engine::invocation_scope::InvocationScopes;
use wamn_engine::invocation_trace::invocation_trace;
use wamn_package::PackageName;
use wamn_package::event_topic::EventTopic;
use wash_runtime::engine::ctx::{ActiveCtx, SharedCtx};
use wash_runtime::wasmtime::component::Accessor;

use super::bindings::wamn::topic::publisher::{self, PublishError};
use super::resources::plugin_of;
use super::scope_registry::{self, Authority};
use super::topic_sender::{ATTEMPT_LIMIT, SendFailure, TopicMessage, acknowledged};
use super::{OperationHost, invocation};

const MAX_BODY_BYTES: usize = 1_000_000;

static PUBLISH_DURATION_MS: LazyLock<Histogram<f64>> = LazyLock::new(|| {
    opentelemetry::global::meter("wamn-topic")
        .f64_histogram("wamn.topic.duration_ms")
        .with_description("wamn:topic publish latency in ms, by effect.operation")
        .build()
});

/// Why the host refuses a message before it tries to send it.
#[derive(Debug)]
pub enum TopicRefusal {
    ReadOperation,
    /// The text names the broken rule.
    InvalidTopic(String),
    TooLarge,
}

impl std::fmt::Display for TopicRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadOperation => formatter.write_str("a read operation cannot publish"),
            Self::InvalidTopic(rule) => formatter.write_str(rule),
            Self::TooLarge => write!(formatter, "the body has more than {MAX_BODY_BYTES} bytes"),
        }
    }
}

impl std::error::Error for TopicRefusal {}

impl From<TopicRefusal> for PublishError {
    fn from(refusal: TopicRefusal) -> Self {
        match refusal {
            TopicRefusal::ReadOperation => Self::ReadOperation,
            TopicRefusal::InvalidTopic(rule) => Self::InvalidTopic(rule),
            TopicRefusal::TooLarge => Self::TooLarge,
        }
    }
}

/// Check the operation, the name, the package and the body size, in this order.
///
/// `can_publish_as` tells whether the component can publish topics of a package.
/// The current span records the name, if it has the field `wamn.topic.name`.
///
/// # Errors
///
/// Returns the first broken rule.
pub fn check_topic(
    read: bool,
    topic: &str,
    body: &str,
    can_publish_as: impl FnOnce(&PackageName) -> bool,
) -> Result<EventTopic, TopicRefusal> {
    if read {
        return Err(TopicRefusal::ReadOperation);
    }
    let topic = EventTopic::exact_topic(topic)
        .map_err(|error| TopicRefusal::InvalidTopic(error.to_string()))?;
    if !can_publish_as(&topic.package) {
        return Err(TopicRefusal::InvalidTopic(
            "a component publishes only topics of its own package or of a base package".into(),
        ));
    }
    tracing::Span::current().record("wamn.topic.name", tracing::field::display(&topic));
    if body.len() > MAX_BODY_BYTES {
        return Err(TopicRefusal::TooLarge);
    }
    Ok(topic)
}

impl publisher::Host for ActiveCtx<'_> {}

impl<T: 'static + Send> publisher::HostWithStore<T> for SharedCtx {
    async fn publish(
        accessor: &Accessor<T, Self>,
        topic: String,
        body: String,
    ) -> wash_runtime::wasmtime::Result<Result<(), PublishError>> {
        let (plugin, scope, trace) = accessor.with(|mut access| {
            let mut ctx = access.get();
            Ok::<_, wash_runtime::wasmtime::Error>((
                plugin_of(&ctx)?,
                std::sync::Arc::clone(&ctx.component_id),
                invocation_trace(&mut ctx),
            ))
        })?;
        Ok(trace.run(plugin.publish_topic(&scope, &topic, body)).await)
    }
}

impl OperationHost {
    /// Publish one message for the operation of `scope` and record it in one span.
    async fn publish_topic(
        &self,
        scope: &str,
        topic: &str,
        body: String,
    ) -> Result<(), PublishError> {
        let started = Instant::now();
        let project = scope_registry::project_for(&self.scopes, scope);
        let project_env_key = scope_registry::project_env_key_for(&self.scopes, scope);
        let run = scope_registry::current_run_for(&self.scopes, scope);
        let span = effect_span!(
            "wamn.topic",
            EffectIdentity {
                project_env_key: project_env_key.as_ref(),
                project: project.as_str(),
                component: scope,
            },
            run.as_ref().map(|run| EffectRun {
                run_id: run,
                requirement: "",
            }),
            effect.operation = "publish",
            wamn.topic.name = tracing::field::Empty,
            wamn.topic.message_id = tracing::field::Empty,
            wamn.topic.bytes = tracing::field::Empty,
            wamn.topic.queued = tracing::field::Empty,
        );
        let mut outcome = EffectOutcomeGuard::new(&span);
        let result = self
            .publish_in_span(scope, topic, body, &mut outcome)
            .instrument(span)
            .await;
        record_effect_ms(
            &PUBLISH_DURATION_MS,
            EFFECT_OPERATION,
            "publish",
            project.as_str(),
            started.elapsed(),
        );
        result
    }

    async fn publish_in_span(
        &self,
        scope: &str,
        topic: &str,
        body: String,
        outcome: &mut EffectOutcomeGuard,
    ) -> Result<(), PublishError> {
        let span = tracing::Span::current();
        outcome.settle(EffectOutcome::RefusedBeforeDispatch);

        let invocation =
            invocation::invocation(&self.scopes, scope).ok_or(PublishError::Unavailable)?;
        record_graph(&span, Some(invocation.effect_graph()));
        let (app, depth, read, transaction) = self
            .scopes
            .read::<Authority, _>(scope, |record| {
                Some((
                    record.app.as_ref().map(std::sync::Arc::clone)?,
                    record.depth,
                    record.read,
                    record.transaction.clone(),
                ))
            })
            .flatten()
            .ok_or(PublishError::Unavailable)?;
        let component = app
            .components
            .iter()
            .find(|component| component.name == invocation.component.as_str())
            .ok_or(PublishError::Unavailable)?;
        let operation = component
            .operations
            .get(&invocation.operation)
            .ok_or(PublishError::Unavailable)?;
        let sender = self
            .topic_sender
            .as_ref()
            .ok_or(PublishError::Unavailable)?;

        let topic = check_topic(read, topic, &body, |package| {
            component.can_publish_as(package)
        })?;
        let mut trace = http::HeaderMap::new();
        wamn_http::inject_trace_context(&mut trace);
        let message = TopicMessage::new(&app, topic, depth, &trace, body);
        span.record(
            "wamn.topic.message_id",
            tracing::field::display(&message.id),
        );
        span.record("wamn.topic.bytes", message.size());
        if message.payload_size() > sender.max_payload() {
            return Err(PublishError::TooLarge);
        }

        span.record("wamn.topic.queued", transaction.is_some());
        if let Some(transaction) = transaction {
            transaction.session.topics.push(message, sender)?;
            outcome.settle(EffectOutcome::Responded);
            return Ok(());
        }
        // The host took the transaction back. A later rollback could not stop this message.
        if operation.host_transaction {
            return Err(PublishError::Unavailable);
        }
        let execution = self
            .scopes
            .execution(scope)
            .ok_or(PublishError::Unavailable)?;
        let held = sender.hold(message).ok_or(PublishError::Unavailable)?;
        outcome.settle(EffectOutcome::Cancelled);
        let limit = (Instant::now() + ATTEMPT_LIMIT).min(execution.deadline());
        let mut unanswered = Unanswered {
            scopes: &self.scopes,
            scope,
            sent: false,
        };
        let sent = execution
            .run(async {
                let answer = held.dispatch(limit).await?;
                unanswered.sent = true;
                let result = acknowledged(answer, limit).await;
                unanswered.sent = matches!(result, Err(SendFailure::NoAcknowledgement));
                result
            })
            .await;
        outcome.settle(match &sent {
            Some(Ok(())) => EffectOutcome::Responded,
            Some(Err(failure)) => failure.outcome(),
            None if Instant::now() >= execution.deadline() => EffectOutcome::Timeout,
            None => EffectOutcome::Cancelled,
        });
        match sent {
            Some(Ok(())) => Ok(()),
            _ => Err(PublishError::Unavailable),
        }
    }
}

/// A direct send. Its drop records an unknown outcome if a sent message has no answer.
struct Unanswered<'a> {
    scopes: &'a InvocationScopes,
    scope: &'a str,
    sent: bool,
}

impl Drop for Unanswered<'_> {
    fn drop(&mut self) {
        if self.sent {
            scope_registry::set_outcome_unknown(self.scopes, self.scope);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
