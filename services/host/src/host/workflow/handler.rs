//! Resolve a durable against the service's own application before invoking its export.

use super::{Refusal, Workflow, Workload, delivery, wit_run};
use tokio::time::{Duration, Instant};
use tracing::Instrument as _;
use wamn_app::app_config::{AppComponent, AppConfig, AppHandler};
use wamn_engine::{invocation_trace::message_span, operation::EventInput};
use wamn_event::TopicSource;
use wamn_package::{
    canonical_name::CanonicalName,
    event_topic::{EventSource, EventTopic},
};
use wamn_plugin::{HandlerFailure, HandlerFailureType};
use wamn_postgres::{DatabaseCause, DatabaseFault};

pub(super) struct Subscription<'a> {
    pub(super) name: String,
    component: &'a AppComponent,
    pub(super) operation: &'a CanonicalName,
    pub(super) handler: &'a AppHandler,
    pub(super) topic: &'a EventTopic,
}

pub(super) fn subscriptions(app: &AppConfig) -> impl Iterator<Item = Subscription<'_>> {
    app.components
        .iter()
        .flat_map(|component| {
            component
                .operations
                .iter()
                .filter_map(move |(operation, policy)| {
                    Some((component, operation, policy.handler.as_ref()?))
                })
        })
        .flat_map(|(component, operation, handler)| {
            handler.topics.iter().map(move |topic| Subscription {
                name: wamn_registry::resource_names::handler_event_consumer(
                    &handler.package,
                    &handler.operation,
                    topic,
                ),
                component,
                operation,
                handler,
                topic,
            })
        })
}

/// The stream that holds the messages of a topic, and the filter that selects them.
fn stream_and_filter(app: &AppConfig, topic: &EventTopic) -> (String, String) {
    let stream = match topic.source {
        EventSource::DataChange { .. } => wamn_registry::name::stream_name,
        EventSource::Topic(_) => wamn_registry::name::topic_stream_name,
    };
    (
        stream(&app.org, &app.project, &app.env),
        wamn_event::filter_subject(&app.org, &app.project, &app.env, topic),
    )
}

impl Workflow {
    pub(super) async fn handler_consumers(
        &self,
        workload: &Workload,
    ) -> Vec<wit_run::HandlerConsumer> {
        let app = &workload.app;
        let mut consumers = Vec::new();
        for subscription in subscriptions(app) {
            if self.drain.is_draining() {
                break;
            }
            let (stream, filter) = stream_and_filter(app, subscription.topic);
            let ensure = async {
                self.broker
                    .named(workload, stream, subscription.name)
                    .await?
                    .ensure_handler(&filter)
                    .await
            };
            match ensure.await {
                Ok(consumer) => consumers.push(consumer),
                Err(error) => {
                    tracing::error!(?error, handler = %subscription.operation, %filter, "handler consumer unavailable");
                }
            }
        }
        consumers
    }

    pub(super) async fn handle_event(
        &self,
        workload: &Workload,
        subscription: &Subscription<'_>,
        subject: &str,
        headers: &delivery::Headers,
        body: Vec<u8>,
    ) -> Result<(), delivery::Failure> {
        let deadline = Instant::now() + wamn_app::MAX_HOST_CALL_DURATION;
        let app = &workload.app;
        let event = delivery::verify_event(app, subscription.topic, &body, subject, headers)?;
        let (source_app, device) = match event.source {
            Some(TopicSource::App(app)) => (Some(app.into()), None),
            Some(TopicSource::Device(device)) => (None, Some(device.into())),
            None => (None, None),
        };
        let input = EventInput {
            message_id: event.message_id,
            app: source_app,
            device,
            subject: subject.into(),
            body: String::from_utf8(body)
                .map_err(|_| Refusal::InvalidInput("invalid event text".into()))?,
            topic: event.topic.to_string(),
        };
        let mut committing = false;
        let invoke = async {
            let binding = self
                .operations
                .binding(&workload.route)
                .ok_or(Refusal::InvalidAuthority)?;
            let principal = self
                .database
                .executor_read(&app.project, async |connection| {
                    Ok(sqlx::query_scalar::<_, sqlx::types::Uuid>(
                        "SELECT wamn_authority.platform_principal($1)",
                    )
                    .bind(wamn_identity_protocol::WORKFLOW_USER_NAME)
                    .fetch_one(connection)
                    .await?)
                })
                .await
                .map_err(|error| delivery::Failure::database("read workflow principal", &error))?;
            let caller = self
                .postgres
                .workflow_node_caller(
                    &app.project,
                    &workload.project_key,
                    &principal.into(),
                    true,
                    subscription.handler.role.as_str(),
                )
                .await
                .map_err(|error| delivery::Failure::database("read role", &error))?
                .ok_or(Refusal::ActiveRoleRequired)?;
            self.postgres
                .dispatch_event_handler(
                    wamn_plugin::EventHandler {
                        route: &workload.route,
                        component: subscription.component,
                        operation: subscription.operation,
                        caller,
                        depth: event.depth + 1,
                        input,
                    },
                    &binding,
                    deadline,
                    || {
                        let permission = self.drain.admit_commit()?;
                        committing = true;
                        Some(permission)
                    },
                )
                .await
                .map_err(delivery::Failure::Handler)
        };
        // Timers with one deadline can fire in any order. End later, so that an
        // attempt that ends at its deadline reports its own failure.
        tokio::time::timeout_at(
            deadline + Duration::from_millis(1),
            invoke.instrument(message_span(
                &headers.others,
                || tracing::info_span!("wamn.handler", handler = %subscription.operation),
            )),
        )
        .await
        .unwrap_or_else(|_| {
            Err(if committing {
                delivery::Failure::Handler(HandlerFailure {
                    cause: Some(DatabaseCause {
                        step: "commit",
                        fault: DatabaseFault::Type("deadline elapsed"),
                    }),
                    ..HandlerFailureType::UnknownCommit.into()
                })
            } else {
                Refusal::DeadlineElapsed.into()
            })
        })
    }
}
