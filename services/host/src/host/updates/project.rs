//! One ephemeral Data change consumer per active project.

use super::{Changes, Updates};
use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, PullConsumer, pull};
use futures_util::StreamExt as _;
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use wamn_app::app_config::ReadModel;
use wamn_registry::{ProjectEnvKey, name};

pub(super) struct Project {
    changes: broadcast::Sender<Arc<Changes>>,
    ready: watch::Receiver<bool>,
}

impl Updates {
    pub(super) async fn subscribe(
        self: &Arc<Self>,
        key: &ProjectEnvKey,
    ) -> Option<broadcast::Receiver<Arc<Changes>>> {
        let (receiver, mut ready) = {
            let mut projects = self.projects.lock().await;
            let project = projects.entry(key.clone()).or_insert_with(|| {
                let (started, ready) = watch::channel(false);
                let (changes, _) = broadcast::channel(256);
                tokio::spawn(Arc::clone(self).consume(key.clone(), changes.clone(), started));
                Project { changes, ready }
            });
            (project.changes.subscribe(), project.ready.clone())
        };
        ready.wait_for(|started| *started).await.ok()?;
        (!receiver.is_closed()).then_some(receiver)
    }

    async fn consume(
        self: Arc<Self>,
        key: ProjectEnvKey,
        changes: broadcast::Sender<Arc<Changes>>,
        started: watch::Sender<bool>,
    ) {
        let target = key.triple();
        let stream = name::stream_name(&target.org, &target.project, &target.env);
        let prefix = name::event_prefix(&target.org, &target.project, &target.env);
        let mut created = None;
        let run = async {
            let context = self.native.context().await.map_err(|_| "connect")?;
            let client = context.client();
            let generation = client.statistics().connects.load(Ordering::Relaxed);
            let consumer = context
                .create_consumer_on_stream(consumer_config(), &stream)
                .await
                .map_err(|_| "create")?;
            created = Some((context, consumer.cached_info().name.clone()));
            let mut sequence = consumer.cached_info().delivered.stream_sequence;
            let connected = || {
                client.connection_state() == async_nats::connection::State::Connected
                    && client.statistics().connects.load(Ordering::Relaxed) == generation
            };
            if connected() {
                started.send_replace(true);
            }
            while connected() {
                tokio::time::timeout(
                    Duration::from_secs(5),
                    pull_batch(&consumer, &prefix, &changes, &mut sequence),
                )
                .await
                .map_err(|_| "timeout")??;
            }
            Err::<(), _>("disconnected")
        };
        {
            tokio::pin!(run);
            loop {
                let failure = tokio::select! {
                    biased;
                    () = changes.closed() => None,
                    result = &mut run => result.err(),
                };
                let mut projects = self.projects.lock().await;
                if failure.is_none() && changes.receiver_count() != 0 {
                    continue;
                }
                projects.remove(&key);
                if let Some(error_type) = failure {
                    tracing::warn!(
                        org = %target.org,
                        env = %target.env,
                        project = %target.project,
                        error_type,
                        "screen update consumer failed"
                    );
                }
                break;
            }
        }
        drop(changes);
        drop(started);
        if let Some((context, name)) = created {
            let _ = context.delete_consumer_from_stream(name, stream).await;
        }
    }
}

pub(super) fn consumer_config() -> pull::Config {
    pull::Config {
        deliver_policy: DeliverPolicy::New,
        ack_policy: AckPolicy::None,
        headers_only: true,
        inactive_threshold: Duration::from_secs(30),
        ..Default::default()
    }
}

pub(super) async fn pull_batch(
    consumer: &PullConsumer,
    prefix: &str,
    changes: &broadcast::Sender<Arc<Changes>>,
    sequence: &mut u64,
) -> Result<(), &'static str> {
    let mut batches = consumer
        .batch()
        .max_messages(256)
        .expires(Duration::from_secs(2))
        .messages()
        .await
        .map_err(|_| "pull")?
        .ready_chunks(256);
    while let Some(batch) = batches.next().await {
        let mut models = Changes::new();
        for message in batch {
            let message = message.map_err(|_| "read")?;
            *sequence = sequence.checked_add(1).ok_or("gap")?;
            if message.info().map_err(|_| "metadata")?.stream_sequence != *sequence {
                return Err("gap");
            }
            let (package, model) =
                wamn_event::parse_subject(prefix, &message.subject).ok_or("subject")?;
            models.insert(ReadModel {
                package: package.parse().map_err(|_| "subject")?,
                model: model.parse().map_err(|_| "subject")?,
            });
        }
        let _ = changes.send(Arc::new(models));
    }
    // A lost final delivery has no later message to reveal the gap.
    if consumer
        .get_info()
        .await
        .map_err(|_| "info")?
        .delivered
        .stream_sequence
        != *sequence
    {
        return Err("gap");
    }
    Ok(())
}
