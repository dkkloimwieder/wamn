//! One temporary consumer per project for each active stream.

use super::{Bytes, Changes, Topics, Updates};
use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, PullConsumer, pull};
use futures_util::StreamExt as _;
use std::collections::BTreeMap;
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, broadcast, mpsc, oneshot, watch};
use wamn_app::app_config::ReadModel;
use wamn_event::{TopicSource, TopicSubject};
use wamn_registry::{ProjectEnvKey, Triple, name};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Source {
    Changes,
    Topics,
}

type Ready = Option<Arc<PullConsumer>>;
type Listeners = Arc<Mutex<Vec<Listener>>>;

#[derive(Clone)]
enum Feed {
    Changes(broadcast::Sender<Arc<Changes>>),
    Topics(Listeners),
}

pub(super) struct Project {
    feed: Feed,
    started: watch::Sender<Ready>,
}

pub(super) struct Subscription {
    pub receiver: broadcast::Receiver<Arc<Changes>>,
    _ready: watch::Receiver<Ready>,
}

pub(super) struct Messages {
    pub receiver: mpsc::Receiver<Queued>,
    pub ready: watch::Receiver<Ready>,
    pub ended: oneshot::Receiver<()>,
}

pub(super) struct Queued {
    pub bytes: Bytes,
    _space: OwnedSemaphorePermit,
}

pub(super) struct Listener {
    topics: Arc<Topics>,
    after: u64,
    sender: mpsc::Sender<Queued>,
    space: Arc<Semaphore>,
    _end: oneshot::Sender<()>,
}

impl Listener {
    fn new(
        topics: Arc<Topics>,
        after: u64,
    ) -> (Self, mpsc::Receiver<Queued>, oneshot::Receiver<()>) {
        let (sender, receiver) = mpsc::channel(256);
        let (end, ended) = oneshot::channel();
        (
            Self {
                topics,
                after,
                sender,
                space: Arc::new(Semaphore::new(8 << 20)),
                _end: end,
            },
            receiver,
            ended,
        )
    }

    fn send(&self, bytes: &Bytes) -> Option<()> {
        let space = Arc::clone(&self.space)
            .try_acquire_many_owned(u32::try_from(bytes.len()).ok()?)
            .ok()?;
        self.sender
            .try_send(Queued {
                bytes: bytes.clone(),
                _space: space,
            })
            .ok()
    }
}

struct Encoded {
    bytes: Box<[u8]>,
    _space: OwnedSemaphorePermit,
}
impl AsRef<[u8]> for Encoded {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(serde::Serialize)]
struct Message<'a> {
    reference: &'a str,
    topic: &'a wamn_package::event_topic::EventTopic,
    #[serde(skip_serializing_if = "Option::is_none")]
    app: Option<&'a wamn_registry::AppName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device: Option<&'a wamn_registry::DeviceName>,
    body: &'a str,
}

fn encode(
    budget: &Arc<Semaphore>,
    reference: &str,
    subject: &TopicSubject,
    body: &str,
) -> Option<Bytes> {
    let (app, device) = match &subject.source {
        TopicSource::App(name) => (Some(name), None),
        TopicSource::Device(name) => (None, Some(name)),
    };
    let mut bytes = b"event: message\ndata: ".to_vec();
    serde_json::to_writer(
        &mut bytes,
        &Message {
            reference,
            topic: &subject.topic,
            app,
            device,
            body,
        },
    )
    .expect("message fields serialize as strings");
    bytes.extend_from_slice(b"\n\n");
    let space = Arc::clone(budget)
        .try_acquire_many_owned(u32::try_from(bytes.len()).ok()?)
        .ok()?;
    Some(Bytes::from_owner(Encoded {
        bytes: bytes.into_boxed_slice(),
        _space: space,
    }))
}

fn deliver(
    listeners: &mut Vec<Listener>,
    budget: &Arc<Semaphore>,
    sequence: u64,
    subject: &TopicSubject,
    payload: &[u8],
) {
    let body = std::str::from_utf8(payload);
    if body.is_err() {
        tracing::warn!(sequence, "invalid screen topic UTF-8");
    }
    let mut encoded = BTreeMap::new();
    let mut full = false;
    listeners.retain(|listener| {
        if listener.sender.is_closed() {
            return false;
        }
        if sequence <= listener.after {
            return true;
        }
        for (reference, topic) in listener.topics.iter() {
            if !topic.matches(subject) {
                continue;
            }
            let Ok(body) = body else { return false };
            if !encoded.contains_key(reference) {
                encoded.insert(reference.clone(), encode(budget, reference, subject, body));
            }
            let frame = &encoded[reference];
            let Some(bytes) = frame else {
                full = true;
                return false;
            };
            if listener.send(bytes).is_none() {
                return false;
            }
        }
        true
    });
    if full {
        tracing::warn!(sequence, "screen message memory limit reached");
    }
}

impl Updates {
    async fn join(
        self: &Arc<Self>,
        key: &ProjectEnvKey,
        source: Source,
    ) -> (Feed, watch::Receiver<Ready>) {
        let mut projects = self.projects.lock().await;
        let project = projects.entry((key.clone(), source)).or_insert_with(|| {
            let (started, _) = watch::channel(None);
            let feed = match source {
                Source::Changes => Feed::Changes(broadcast::channel(256).0),
                Source::Topics => Feed::Topics(Arc::default()),
            };
            tokio::spawn(Arc::clone(self).consume(
                key.clone(),
                source,
                feed.clone(),
                started.clone(),
            ));
            Project { feed, started }
        });
        (project.feed.clone(), project.started.subscribe())
    }

    pub(super) async fn subscribe(self: &Arc<Self>, key: &ProjectEnvKey) -> Option<Subscription> {
        let (Feed::Changes(changes), mut ready) = self.join(key, Source::Changes).await else {
            unreachable!()
        };
        let receiver = changes.subscribe();
        ready.wait_for(Option::is_some).await.ok()?;
        Some(Subscription {
            receiver,
            _ready: ready,
        })
    }

    pub(super) async fn messages(
        self: &Arc<Self>,
        key: &ProjectEnvKey,
        topics: Arc<Topics>,
    ) -> Option<Messages> {
        let (Feed::Topics(listeners), mut ready) = self.join(key, Source::Topics).await else {
            unreachable!()
        };
        let consumer = Arc::clone(ready.wait_for(Option::is_some).await.ok()?.as_ref()?);
        // Messages stored between this snapshot and ready may arrive or be skipped.
        let info = consumer.get_info().await.ok()?;
        let after = info
            .delivered
            .stream_sequence
            .checked_add(info.num_pending)?;
        let (listener, receiver, ended) = Listener::new(topics, after);
        let mut listeners = listeners.lock().await;
        listeners.retain(|listener| !listener.sender.is_closed());
        listeners.push(listener);
        Some(Messages {
            receiver,
            ready,
            ended,
        })
    }

    async fn consume(
        self: Arc<Self>,
        key: ProjectEnvKey,
        source: Source,
        feed: Feed,
        started: watch::Sender<Ready>,
    ) {
        let target = key.triple();
        let stream = match source {
            Source::Changes => name::stream_name(&target.org, &target.project, &target.env),
            Source::Topics => name::topic_stream_name(&target.org, &target.project, &target.env),
        };
        let mut config = consumer_config();
        config.headers_only = source == Source::Changes;
        let prefix = name::event_prefix(&target.org, &target.project, &target.env);
        let mut created = None;
        let run = async {
            let context = self.native.context().await.map_err(|_| "connect")?;
            let client = context.client();
            let generation = client.statistics().connects.load(Ordering::Relaxed);
            let consumer = context
                .create_consumer_on_stream(config, &stream)
                .await
                .map_err(|_| "create")?;
            created = Some((context, consumer.cached_info().name.clone()));
            let consumer = Arc::new(consumer);
            let mut sequence = consumer.cached_info().delivered.stream_sequence;
            let connected = || {
                client.connection_state() == async_nats::connection::State::Connected
                    && client.statistics().connects.load(Ordering::Relaxed) == generation
            };
            if connected() {
                started.send_replace(Some(Arc::clone(&consumer)));
            }
            let delivery = match &feed {
                Feed::Changes(changes) => Delivery::Changes(changes),
                Feed::Topics(listeners) => Delivery::Topics {
                    listeners,
                    target: &target,
                    budget: &self.budget,
                },
            };
            while connected() {
                tokio::time::timeout(
                    Duration::from_secs(5),
                    pull_batch(&consumer, &prefix, delivery, &mut sequence),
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
                    () = started.closed() => None,
                    result = &mut run => result.err(),
                };
                let mut projects = self.projects.lock().await;
                if failure.is_none() && started.receiver_count() != 0 {
                    continue;
                }
                projects.remove(&(key, source));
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
        drop(feed);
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

#[derive(Clone, Copy)]
pub(super) enum Delivery<'a> {
    Changes(&'a broadcast::Sender<Arc<Changes>>),
    Topics {
        listeners: &'a Listeners,
        target: &'a Triple,
        budget: &'a Arc<Semaphore>,
    },
}

impl<'a> From<&'a broadcast::Sender<Arc<Changes>>> for Delivery<'a> {
    fn from(sender: &'a broadcast::Sender<Arc<Changes>>) -> Self {
        Self::Changes(sender)
    }
}

pub(super) async fn pull_batch<'a>(
    consumer: &PullConsumer,
    prefix: &str,
    delivery: impl Into<Delivery<'a>>,
    sequence: &mut u64,
) -> Result<(), &'static str> {
    let delivery = delivery.into();
    let start = *sequence;
    let batch = match delivery {
        Delivery::Changes(_) => consumer.batch(),
        Delivery::Topics { .. } => consumer.batch().max_bytes(2 << 20),
    };
    let mut batches = batch
        .max_messages(256)
        .expires(Duration::from_secs(2))
        .messages()
        .await
        .map_err(|_| "pull")?
        .ready_chunks(256);
    let mut interrupted = false;
    'pull: while let Some(batch) = batches.next().await {
        let mut models = Changes::new();
        for message in batch {
            let message = match message {
                Ok(message) => message,
                Err(_) if matches!(delivery, Delivery::Topics { .. }) => {
                    interrupted = true;
                    break 'pull;
                }
                Err(_) => return Err("read"),
            };
            *sequence = sequence.checked_add(1).ok_or("gap")?;
            if message.info().map_err(|_| "metadata")?.stream_sequence != *sequence {
                return Err("gap");
            }
            match &delivery {
                Delivery::Changes(_) => {
                    let (package, model) =
                        wamn_event::parse_subject(prefix, &message.subject).ok_or("subject")?;
                    models.insert(ReadModel {
                        package: package.parse().map_err(|_| "subject")?,
                        model: model.parse().map_err(|_| "subject")?,
                    });
                }
                Delivery::Topics {
                    listeners,
                    target,
                    budget,
                } => {
                    let Some(subject) = wamn_event::parse_topic_subject(
                        &target.org,
                        &target.project,
                        &target.env,
                        &message.subject,
                    ) else {
                        tracing::warn!(sequence = *sequence, "invalid screen topic subject");
                        continue;
                    };
                    deliver(
                        &mut *listeners.lock().await,
                        budget,
                        *sequence,
                        &subject,
                        &message.payload,
                    );
                }
            }
        }
        if let Delivery::Changes(changes) = delivery {
            let _ = changes.send(Arc::new(models));
        }
    }
    // async-nats reports the byte limit as an error. The unfiltered consumer's
    // delivered sequence reveals a lost final message even on a short pull.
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
    // The chart allows 1 MiB payloads. Never retry a pull that cannot fit one.
    if interrupted && *sequence == start {
        return Err("no progress");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Topic, comments, event, forward, response_channel};
    use super::*;
    use http_body_util::BodyExt as _;

    fn topics(sources: Vec<TopicSource>) -> anyhow::Result<Arc<Topics>> {
        Ok(Arc::new(Topics::from([(
            "tracker:notice/live".into(),
            Topic {
                patterns: vec!["tracker.notice.*".parse()?],
                sources,
            },
        )])))
    }

    fn subject() -> anyhow::Result<TopicSubject> {
        Ok(TopicSubject {
            topic: "tracker.notice.new".parse()?,
            source: TopicSource::App("sales".parse()?),
        })
    }

    #[test]
    fn invalid_utf8_ends_only_matching_streams() -> anyhow::Result<()> {
        let budget = Arc::new(Semaphore::new(1024));
        let (matching, first, _) = Listener::new(topics(vec![])?, 0);
        let filtered = topics(vec![TopicSource::Device("meter".parse()?)])?;
        let (other, mut second, _) = Listener::new(filtered, 0);
        let mut listeners = vec![matching, other];
        let mut subject = subject()?;
        deliver(&mut listeners, &budget, 1, &subject, &[0xff]);
        assert!(first.is_closed());
        subject.source = TopicSource::Device("meter".parse()?);
        deliver(&mut listeners, &budget, 2, &subject, b"next");
        second.try_recv()?;
        Ok(())
    }

    #[test]
    fn message_text_and_shared_space() -> anyhow::Result<()> {
        let budget = Arc::new(Semaphore::new(1024));
        let mut subject = subject()?;
        let (one, mut first, _) = Listener::new(topics(vec![])?, 0);
        let (two, mut second, _) = Listener::new(topics(vec![])?, 1);
        let mut listeners = vec![one, two];
        deliver(&mut listeners, &budget, 1, &subject, b"a\nb");
        assert!(second.try_recv().is_err());
        assert!(
            first.try_recv()?.bytes
                == "event: message\ndata: {\"reference\":\"tracker:notice/live\",\"topic\":\"tracker.notice.new\",\"app\":\"sales\",\"body\":\"a\\nb\"}\n\n"
        );
        subject.source = TopicSource::Device("meter".parse()?);
        deliver(&mut listeners, &budget, 2, &subject, b"new");
        let bytes = first.try_recv()?.bytes;
        assert!(
            bytes
                == "event: message\ndata: {\"reference\":\"tracker:notice/live\",\"topic\":\"tracker.notice.new\",\"device\":\"meter\",\"body\":\"new\"}\n\n"
        );
        assert_eq!(budget.available_permits() + bytes.len(), 1024);
        drop(bytes);
        assert!(budget.available_permits() < 1024);
        drop(second.try_recv()?);
        assert_eq!(budget.available_permits(), 1024);
        deliver(&mut listeners, &budget, 3, &subject, &[b'x'; 1024]);
        assert!(first.is_closed() && second.is_closed());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn slow_reader_ends_the_stream() -> anyhow::Result<()> {
        let budget = Arc::new(Semaphore::new(32 << 20));
        let (listener, queue, _) = Listener::new(topics(vec![])?, 0);
        let mut listeners = vec![listener];
        let subject = subject()?;
        deliver(&mut listeners, &budget, 1, &subject, b"item");
        let remaining = budget.available_permits();
        for sequence in 2..=256 {
            deliver(&mut listeners, &budget, sequence, &subject, b"item");
        }
        let (outgoing, incoming) = mpsc::channel(1);
        let (frames, mut response) = response_channel(Some(incoming));
        tokio::time::timeout(Duration::from_secs(76), async move {
            tokio::select! {
                () = comments(&frames) => (),
                () = forward(queue, outgoing) => panic!("stream ended early"),
            }
            assert_eq!(frames.capacity(), 0);
        })
        .await?;
        assert_eq!(budget.available_permits(), remaining);
        assert!(response.body_mut().frame().await.is_none());
        assert_eq!(budget.available_permits(), 32 << 20);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn burst_keeps_comments_and_changes_separate() -> anyhow::Result<()> {
        let budget = Arc::new(Semaphore::new(32 << 20));
        let subject = subject()?;
        let (slow, slow_messages, _) = Listener::new(topics(vec![])?, 0);
        let (fast, fast_messages, _) = Listener::new(topics(vec![])?, 0);
        let mut listeners = vec![slow, fast];
        let (_control, mut stalled) = response_channel(Some(slow_messages));
        let (control, mut response) = response_channel(Some(fast_messages));
        for n in 1..=256 {
            deliver(&mut listeners, &budget, n, &subject, b"item");
        }
        tokio::select! {
            ()=comments(&control)=>panic!("comment ended the stream"),
            ()=tokio::time::sleep(Duration::from_secs(16))=>{}
        }
        control.try_send(event("changed", &["tracker:issue/list"]))?;
        for prefix in [":", "event: changed", "event: message"] {
            let frame = response.body_mut().frame().await.unwrap().unwrap();
            assert!(frame.data_ref().unwrap().starts_with(prefix.as_bytes()));
        }
        deliver(&mut listeners, &budget, 257, &subject, b"last");
        assert!(stalled.body_mut().frame().await.is_none());
        for _ in 1..256 {
            assert!(response.body_mut().frame().await.is_some());
        }
        let frame = response.body_mut().frame().await.unwrap().unwrap();
        assert!(frame.data_ref().unwrap().ends_with(b"\"last\"}\n\n"));
        Ok(())
    }

    #[test]
    fn longest_body_fits_once() -> anyhow::Result<()> {
        let budget = Arc::new(Semaphore::new(32 << 20));
        let (listener, receiver, _) = Listener::new(topics(vec![])?, 0);
        let mut listeners = vec![listener];
        let body = "\0".repeat(1_000_000);
        deliver(&mut listeners, &budget, 1, &subject()?, body.as_bytes());
        assert!(!receiver.is_closed());
        deliver(&mut listeners, &budget, 2, &subject()?, body.as_bytes());
        assert!(receiver.is_closed());
        Ok(())
    }
}
