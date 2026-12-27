//! Consumers of the environment account through the host's native connection.

use anyhow::Context as _;
use async_nats::jetstream;
use std::sync::Arc;
use std::time::Duration;
use wamn_broker::nats::NativeConnection;
use wamn_package::canonical_name::CanonicalName;

use super::Workload;

pub(super) struct Broker(pub(super) Arc<NativeConnection>);

impl Broker {
    pub(super) async fn consumer(
        &self,
        workload: &Workload,
        workflow_id: &CanonicalName,
    ) -> anyhow::Result<Consumer> {
        let app = &workload.app;
        self.named(
            workload,
            wamn_registry::name::stream_name(&app.org, &app.project, &app.env),
            wamn_registry::resource_names::workflow_event_consumer(&app.app, workflow_id),
        )
        .await
    }

    pub(super) async fn named(
        &self,
        workload: &Workload,
        stream: String,
        name: String,
    ) -> anyhow::Result<Consumer> {
        let app = &workload.app;
        let context = self.0.context().await.with_context(|| {
            format!("connect to the workflow broker for {}/{}", app.org, app.env)
        })?;
        Ok(Consumer {
            context: Arc::clone(context),
            stream,
            name,
        })
    }
}

pub(super) struct Consumer {
    context: Arc<jetstream::Context>,
    stream: String,
    name: String,
}

impl Consumer {
    pub(super) async fn last_sequence(&self) -> anyhow::Result<u64> {
        let source = self
            .context
            .get_stream(&self.stream)
            .await
            .with_context(|| format!("read workflow source stream {}", self.stream))?;
        Ok(source.cached_info().state.last_sequence)
    }

    pub(super) async fn exists(&self) -> anyhow::Result<bool> {
        match self
            .context
            .get_consumer_from_stream::<jetstream::consumer::pull::Config, _, _>(
                &self.name,
                &self.stream,
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(error) if consumer_missing(&error) => Ok(false),
            Err(error) => {
                Err(error).with_context(|| format!("read workflow consumer {}", self.name))
            }
        }
    }

    fn config(&self, filter: &str) -> jetstream::consumer::pull::Config {
        jetstream::consumer::pull::Config {
            max_deliver: -1,
            max_waiting: 64,
            ..wamn_broker::events::event_consumer_config(
                &self.name,
                filter,
                Duration::from_secs(30),
                5,
            )
        }
    }

    pub(super) async fn ensure_handler(
        self,
        filter: &str,
    ) -> anyhow::Result<super::wit_run::HandlerConsumer> {
        if !self.exists().await? {
            let config = jetstream::consumer::pull::Config {
                deliver_policy: jetstream::consumer::DeliverPolicy::New,
                inactive_threshold: Duration::from_hours(7 * 24),
                ..self.config(filter)
            };
            if let Err(error) = self
                .context
                .create_consumer_strict_on_stream(config, &self.stream)
                .await
                && !self.exists().await?
            {
                return Err(error.into());
            }
        }
        Ok(super::wit_run::HandlerConsumer {
            stream: self.stream,
            consumer: self.name,
        })
    }

    pub(super) async fn create(
        &self,
        filter_subjects: Vec<String>,
        start_sequence: u64,
    ) -> anyhow::Result<()> {
        let config = jetstream::consumer::pull::Config {
            deliver_policy: jetstream::consumer::DeliverPolicy::ByStartSequence { start_sequence },
            filter_subjects,
            ..self.config("")
        };
        self.context
            .create_consumer_strict_on_stream(config, &self.stream)
            .await
            .with_context(|| format!("create workflow consumer {}", self.name))?;
        Ok(())
    }

    pub(super) async fn delete(&self) -> anyhow::Result<()> {
        match self
            .context
            .delete_consumer_from_stream(&self.name, &self.stream)
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if consumer_missing(&error) => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("delete workflow consumer {}", self.name))
            }
        }
    }
}

fn consumer_missing(error: &jetstream::stream::ConsumerError) -> bool {
    use jetstream::{ErrorCode, stream::ConsumerErrorKind};
    matches!(
        error.kind(),
        ConsumerErrorKind::JetStream(error)
            if matches!(error.error_code(), ErrorCode::CONSUMER_NOT_FOUND | ErrorCode::STREAM_NOT_FOUND)
    )
}

#[cfg(test)]
mod devices;
#[cfg(test)]
mod handlers;
#[cfg(test)]
mod topics;
