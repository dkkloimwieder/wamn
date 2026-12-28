//! Topic messages of the device.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use async_nats::connection::State;
use async_nats::jetstream;
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use wamn_component_policy::AdmittedComponent;
use wamn_engine::invocation_scope::{INVOCATION_SCOPES_ID, InvocationExecution, InvocationScopes};
use wamn_event::{DeviceCoordinate, TopicSource};
use wamn_package::PackageName;
use wamn_package::event_topic::EventTopic;
use wamn_plugin::{
    ATTEMPT_LIMIT, SendFailure, TopicMessage, TopicRefusal, acknowledged, check_topic,
};
use wash_runtime::engine::ctx::{ActiveCtx, SharedCtx, extract_active_ctx};
use wash_runtime::engine::workload::WorkloadItem;
use wash_runtime::plugin::{HostPlugin, WitInterfaces};
use wash_runtime::wasmtime::component::Accessor;
use wash_runtime::wit::{WitInterface, WitWorld};

use crate::connection::bounded;
use crate::pending::{Delivery, Destination, Pending, Refusal, Saved};
use crate::platform;
use crate::writes::Writes;

mod bindings {
    // Without `tracing`: the generated trace event would hold the message body.
    wash_runtime::wasmtime::component::bindgen!({
        path: "../../wit/wamn-topic",
        inline: "package wamn:edge; world edge-topic { import wamn:topic/publisher@0.1.0; }",
        imports: { default: async | trappable },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}

use bindings::wamn::topic::publisher::{self, PublishError};

const PUBLISHER: &str = "wamn:topic/publisher@0.1.0";
const TOPICS_ID: &str = "wamn-edge-topics";
/// The method of the row of a stored message.
const STORED_METHOD: &str = "publish";
const OVER_SERVER_LIMIT: &str = "the message is over the limit of the server";

/// Refuse a release that publishes from an edge without a platform login.
pub(crate) fn require_platform(components: &[AdmittedComponent]) -> anyhow::Result<()> {
    for fact in components {
        anyhow::ensure!(
            !fact.imports.iter().any(|import| import == PUBLISHER),
            "package {} component {} publishes topic messages, so the edge needs [platform]",
            fact.target.package_id,
            fact.component
        );
    }
    Ok(())
}

/// The operation that a publish call belongs to.
#[derive(Debug)]
pub(crate) struct Caller {
    pub package: PackageName,
    pub read: bool,
    pub depth: u32,
    pub traceparent: Option<String>,
    pub tracestate: Option<String>,
}

/// Sends topic messages with the login of the device.
#[derive(Debug)]
pub(crate) struct Publisher {
    context: jetstream::Context,
    org: wamn_registry::OrgId,
    project: wamn_registry::ProjectId,
    env: wamn_registry::EnvName,
    source: TopicSource,
}

impl Publisher {
    pub(crate) fn new(client: async_nats::Client, device: DeviceCoordinate) -> Self {
        Self {
            // The caller of `send` sets the only time limit.
            context: jetstream::ContextBuilder::new()
                .timeout(Duration::MAX)
                .build(client),
            org: device.org,
            project: device.project,
            env: device.env,
            source: TopicSource::Device(device.device),
        }
    }

    /// Build the message `id` with the subject of this device.
    pub(crate) fn message(
        &self,
        id: uuid::Uuid,
        topic: EventTopic,
        depth: u32,
        traceparent: Option<&str>,
        tracestate: Option<&str>,
        body: String,
    ) -> TopicMessage {
        let subject = self.subject(&topic);
        TopicMessage::with_subject(id, subject, topic, depth, traceparent, tracestate, body)
    }

    fn subject(&self, topic: &EventTopic) -> String {
        wamn_event::topic_subject(&self.org, &self.project, &self.env, &self.source, topic)
    }

    fn restore(&self, row: &mut Saved) -> Result<TopicMessage, RestoreError> {
        let subject =
            wamn_event::parse_topic_subject(&self.org, &self.project, &self.env, &row.path)
                .ok_or(RestoreError::OtherLogin)?;
        if subject.source != self.source {
            return Err(RestoreError::OtherLogin);
        }
        let headers: Vec<(String, String)> =
            serde_json::from_str(&row.headers).map_err(|_| RestoreError::Invalid)?;
        TopicMessage::from_headers(
            row.path.clone(),
            subject.topic,
            &headers,
            std::mem::take(&mut row.body),
        )
        .ok_or(RestoreError::Invalid)
    }

    fn is_connected(&self) -> bool {
        self.context.client().connection_state() == State::Connected
    }

    /// Whether the server takes a message of this size. Before the first connect, the limit is
    /// the 1 MiB default of the client.
    fn fits(&self, message: &TopicMessage) -> bool {
        message.payload_size() <= self.context.client().max_payload()
    }

    /// Make one attempt and wait for the JetStream acknowledgement until `limit`.
    pub(crate) async fn send(
        &self,
        message: &TopicMessage,
        limit: Instant,
    ) -> Result<(), SendFailure> {
        let answer = message.dispatch(&self.context, limit).await?;
        acknowledged(answer, limit).await
    }
}

enum RestoreError {
    OtherLogin,
    Invalid,
}

/// Sends the stored topic messages.
pub(crate) struct StoredTopics {
    publisher: Publisher,
    platform: watch::Receiver<platform::State>,
}

impl StoredTopics {
    pub(crate) fn new(publisher: Publisher, platform: watch::Receiver<platform::State>) -> Self {
        Self {
            publisher,
            platform,
        }
    }
}

impl Destination for StoredTopics {
    async fn deliver(&self, row: &mut Saved, limit: Instant) -> Delivery {
        let message = match self.publisher.restore(row) {
            Ok(message) => message,
            Err(RestoreError::OtherLogin) => {
                return Delivery::Refused(
                    "the message belongs to another device or project".into(),
                );
            }
            Err(RestoreError::Invalid) => return Delivery::Refused("invalid saved message".into()),
        };
        // The client refuses such a message without an answer. It must not stop the later ones.
        if self.publisher.is_connected() && !self.publisher.fits(&message) {
            return Delivery::Refused(OVER_SERVER_LIMIT.into());
        }
        match self.publisher.send(&message, limit).await {
            Ok(()) => Delivery::Answer(Ok(())),
            Err(failure @ SendFailure::Refused(_)) => Delivery::Answer(Err(Refusal {
                status: None,
                message: failure.to_string(),
                code: None,
            })),
            Err(failure) => Delivery::Down(failure.to_string()),
        }
    }

    fn restored(&self) -> impl Future<Output = ()> + Send {
        platform::next_connect(&self.platform)
    }
}

/// Provides `wamn:topic/publisher` to the components of the release.
#[derive(Debug)]
pub(crate) struct Topics {
    publisher: Publisher,
    /// Saves each message. None means that the edge sends it directly.
    pending: Option<Arc<Pending>>,
    scopes: Arc<InvocationScopes>,
}

/// The error for the component and the reason for the log.
type Failure = (PublishError, String);

fn unavailable(reason: impl Into<String>) -> Failure {
    (PublishError::Unavailable, reason.into())
}

impl Topics {
    pub(crate) fn new(
        publisher: Publisher,
        pending: Option<Arc<Pending>>,
        scopes: Arc<InvocationScopes>,
    ) -> Self {
        Self {
            publisher,
            pending,
            scopes,
        }
    }

    async fn publish(
        &self,
        caller: &Caller,
        execution: &InvocationExecution,
        writes: &Writes,
        topic: &str,
        body: String,
    ) -> Result<(), Failure> {
        let topic = check_topic(caller.read, topic, &body, |package| {
            *package == caller.package
        })
        .map_err(|refusal| {
            let reason = refusal.to_string();
            let error = match refusal {
                TopicRefusal::ReadOperation => PublishError::ReadOperation,
                TopicRefusal::InvalidTopic(rule) => PublishError::InvalidTopic(rule),
                TopicRefusal::TooLarge => PublishError::TooLarge,
            };
            (error, reason)
        })?;
        let message = self.publisher.message(
            uuid::Uuid::now_v7(),
            topic,
            caller.depth,
            caller.traceparent.as_deref(),
            caller.tracestate.as_deref(),
            body,
        );
        if !self.publisher.fits(&message) {
            return Err((PublishError::TooLarge, OVER_SERVER_LIMIT.into()));
        }
        match &self.pending {
            Some(pending) => save(pending, message, execution, writes).await,
            None => self.send_now(&message, execution, writes).await,
        }
    }

    /// Send once. Only a message without an answer counts as a possible effect.
    async fn send_now(
        &self,
        message: &TopicMessage,
        execution: &InvocationExecution,
        writes: &Writes,
    ) -> Result<(), Failure> {
        let limit = (Instant::now() + ATTEMPT_LIMIT).min(execution.deadline());
        execution
            .run(async {
                writes
                    .begin()
                    .map_err(|error| unavailable(error.to_string()))?;
                // A drop from here on keeps the possible effect.
                let sent = self.publisher.send(message, limit).await;
                if matches!(&sent, Err(failure) if !matches!(failure, SendFailure::NoAcknowledgement))
                {
                    writes.unsent();
                }
                sent.map_err(|failure| unavailable(failure.to_string()))
            })
            .await
            .unwrap_or_else(|| Err(unavailable("the operation ended")))
    }
}

/// Commit the message to the store. The sender of the topic messages sends it later.
async fn save(
    pending: &Arc<Pending>,
    message: TopicMessage,
    execution: &InvocationExecution,
    writes: &Writes,
) -> Result<(), Failure> {
    let subject = message.subject().to_owned();
    let headers = serde_json::to_string(&message.headers().collect::<Vec<_>>())
        .expect("text headers serialize");
    let save = pending.save(
        writes.clone(),
        None,
        STORED_METHOD.into(),
        subject,
        headers,
        message.into_body(),
    );
    let saved = execution
        .run(timeout_at(execution.deadline(), save))
        .await
        .ok_or_else(|| unavailable("the operation ended"))?
        .map_err(|_| unavailable("save not confirmed before the deadline"))?
        .map_err(|_| unavailable("could not save the message"))?;
    if saved {
        Ok(())
    } else {
        Err(unavailable("message store full"))
    }
}

impl publisher::Host for ActiveCtx<'_> {}
impl<T: Send + 'static> publisher::HostWithStore<T> for SharedCtx {
    async fn publish(
        accessor: &Accessor<T, Self>,
        topic: String,
        body: String,
    ) -> wash_runtime::wasmtime::Result<Result<(), PublishError>> {
        let (topics, call) = accessor.with(|mut access| {
            let ctx = access.get();
            let topics = ctx.try_get_plugin::<Topics>(TOPICS_ID)?;
            let scope = &ctx.component_id;
            let call = topics
                .scopes
                .read(scope, Arc::<Caller>::clone)
                .zip(topics.scopes.execution(scope))
                .zip(topics.scopes.read(scope, Writes::clone));
            Ok::<_, wash_runtime::wasmtime::Error>((topics, call))
        })?;
        let result = match call {
            Some(((caller, execution), writes)) => {
                topics
                    .publish(&caller, &execution, &writes, &topic, body)
                    .await
            }
            None => Err(unavailable("the operation ended")),
        };
        Ok(result.map_err(|(error, reason)| {
            tracing::warn!(topic = %bounded(topic), %reason, "publish failed");
            error
        }))
    }
}

#[async_trait::async_trait]
impl HostPlugin for Topics {
    fn id(&self) -> &'static str {
        TOPICS_ID
    }
    fn world(&self) -> WitWorld {
        WitWorld {
            imports: HashSet::from([WitInterface::from(PUBLISHER)]),
            exports: HashSet::new(),
        }
    }
    async fn on_workload_item_bind<'a>(
        &self,
        item: &mut WorkloadItem<'a>,
        _: WitInterfaces<'_>,
    ) -> anyhow::Result<()> {
        item.add_plugin(INVOCATION_SCOPES_ID, Arc::clone(&self.scopes) as _);
        publisher::add_to_linker::<_, SharedCtx>(item.linker()?, extract_active_ctx)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::StoreAndForward;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use wamn_test_infrastructure::containers;

    fn topics(client: async_nats::Client) -> Topics {
        let device = DeviceCoordinate {
            org: "acme".parse().unwrap(),
            project: "shop".parse().unwrap(),
            env: "dev".parse().unwrap(),
            device: "scale".parse().unwrap(),
        };
        Topics::new(Publisher::new(client, device), None, Arc::default())
    }

    /// Start a server without a topic stream. `merge` adds to its configuration.
    async fn start_nats(merge: Value) -> anyhow::Result<containers::Nats> {
        let rendered = containers::render_platform_with(
            json!({"nats":{"config":{
                "cluster":{"enabled":false}, "resolver":{"enabled":false}, "merge":merge
            }}}),
            &[],
        )?;
        containers::start_nats(&rendered, "").await
    }

    /// Open an empty store for topic messages in `directory`.
    async fn open_pending(directory: &tempfile::TempDir) -> anyhow::Result<Arc<Pending>> {
        let path = directory.path().join("edge.db");
        let store = crate::store::EdgeStore::open(&path).await?;
        let config = toml::from_str(&format!("db='{}'", path.display()))?;
        Pending::new(store, &config, &HashMap::new(), true).await
    }

    async fn save_message(
        pending: &Arc<Pending>,
        publisher: &Publisher,
        size: usize,
    ) -> anyhow::Result<()> {
        let message = publisher.message(
            uuid::Uuid::now_v7(),
            "orders.done".parse()?,
            0,
            None,
            None,
            "b".repeat(size),
        );
        let execution = InvocationExecution::default();
        assert!(
            save(pending, message, &execution, &Writes::default())
                .await
                .is_ok()
        );
        Ok(())
    }

    /// Send the stored messages until the topic status is `ready`, and give that status.
    async fn send_until(
        pending: &Pending,
        publisher: Publisher,
        ready: impl Fn(&Value) -> bool,
    ) -> anyhow::Result<Value> {
        let retry = StoreAndForward {
            max_attempts: 1,
            retry_wait_seconds: 1,
            max_retry_wait_seconds: 1,
            max_reconnect_wait_seconds: 1,
            timeout_seconds: 5,
        };
        let (_sender, platform) = watch::channel(platform::State::default());
        let stored = StoredTopics::new(publisher, platform);
        let status = async {
            loop {
                let status = pending.topics_status().await?.expect("a topic sender");
                if ready(&status) {
                    return anyhow::Ok(status);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::select! {
            () = pending.run(None, &stored, &retry) => unreachable!("the sender does not end"),
            status = tokio::time::timeout(Duration::from_secs(30), status) => status?,
        }
    }

    /// Publish once for a new claim. Give the result and whether the claim has a possible effect.
    async fn publish(topics: &Topics, size: usize) -> (Result<(), PublishError>, bool) {
        let caller = Caller {
            package: "orders".parse().unwrap(),
            read: false,
            depth: 3,
            traceparent: None,
            tracestate: None,
        };
        let execution = InvocationExecution::default();
        let writes = Writes::claimed();
        let result = topics
            .publish(
                &caller,
                &execution,
                &writes,
                "orders.done",
                "b".repeat(size),
            )
            .await;
        (result.map_err(|(error, _)| error), writes.close())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn only_a_publish_without_an_answer_is_a_possible_effect() -> anyhow::Result<()> {
        let server = start_nats(json!({})).await?;
        let client = server.connect_options().connect(server.url()).await?;
        jetstream::new(client.clone())
            .create_stream(jetstream::stream::Config {
                name: "TOPIC".into(),
                subjects: vec!["topic.acme.dev.shop.edge_scale.orders.>".into()],
                max_message_size: 1_000,
                ..Default::default()
            })
            .await?;
        let connected = topics(client);
        // Nothing listens on this port, so the client never connects.
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        drop(listener);
        let disconnected = topics(
            async_nats::ConnectOptions::new()
                .retry_on_initial_connect()
                .connect(format!("nats://{address}"))
                .await?,
        );

        assert!(matches!(publish(&connected, 1).await, (Ok(()), true)));
        let started = Instant::now();
        assert!(matches!(
            publish(&disconnected, 1).await,
            (Err(PublishError::Unavailable), false)
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(matches!(
            publish(&connected, 2_000).await,
            (Err(PublishError::Unavailable), false)
        ));
        server.pause().await?;
        assert!(matches!(
            publish(&connected, 1).await,
            (Err(PublishError::Unavailable), true)
        ));
        server.unpause().await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn a_stored_message_that_can_never_leave_does_not_stop_the_later_ones()
    -> anyhow::Result<()> {
        let server = start_nats(json!({"max_payload":4_000})).await?;
        let client = server.connect_options().connect(server.url()).await?;
        let mut stream = jetstream::new(client.clone())
            .create_stream(jetstream::stream::Config {
                name: "TOPIC".into(),
                subjects: vec!["topic.acme.dev.shop.edge_scale.orders.>".into()],
                ..Default::default()
            })
            .await?;
        let directory = tempfile::tempdir()?;
        let pending = open_pending(&directory).await?;
        let publisher = topics(client).publisher;

        let unreadable = pending.save(
            Writes::default(),
            None,
            STORED_METHOD.into(),
            "orders.done".into(),
            "[]".into(),
            String::new(),
        );
        assert!(unreadable.await?);
        for size in [5_000, 1] {
            save_message(&pending, &publisher, size).await?;
        }
        let status = send_until(&pending, publisher, |status| status["waiting"] == 0).await?;
        assert_eq!(status["failed"], 2);
        assert_eq!(stream.info().await?.state.messages, 1);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn the_status_shows_that_no_stream_takes_a_stored_message() -> anyhow::Result<()> {
        let server = start_nats(json!({})).await?;
        let client = server.connect_options().connect(server.url()).await?;
        let directory = tempfile::tempdir()?;
        let pending = open_pending(&directory).await?;
        let publisher = topics(client).publisher;
        save_message(&pending, &publisher, 1).await?;
        let status = send_until(&pending, publisher, |status| {
            !status["last_error"].is_null()
        })
        .await?;
        assert_eq!(status["last_error"], SendFailure::NoStream.to_string());
        assert_eq!(status["up"], false);
        assert_eq!(status["waiting"], 1);
        Ok(())
    }
}
