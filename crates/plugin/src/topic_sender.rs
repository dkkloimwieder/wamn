//! Published messages from the publish call until the host sends or drops them.

use std::error::Error as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_nats::connection::State;
use async_nats::header::NATS_MESSAGE_ID;
use async_nats::jetstream::ErrorCode;
use async_nats::jetstream::context::{
    Context, PublishAckFuture, PublishError as NatsError, PublishErrorKind,
};
use async_nats::{HeaderMap, HeaderName, HeaderValue};
use bytes::Bytes;
use futures_util::future::join_all;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use wamn_app::app_config::AppConfig;
use wamn_authority::EffectOutcome;
use wamn_broker::nats::NativeConnection;
use wamn_package::event_topic::EventTopic;
use wamn_registry::AppName;
use wamn_routes::edge_call::{TRACEPARENT, TRACESTATE};

use super::bindings::wamn::topic::publisher::PublishError;
use super::operation_sql::CommitFailure;

/// The most bytes of messages that one host holds.
pub const HELD_BYTES: u32 = 64 << 20;
/// The most bytes of messages that one transaction holds.
const TRANSACTION_BYTES: usize = 4 << 20;
/// Parallel attempts for one transaction. A message that waits for its retry does not count.
const PARALLEL_SENDS: usize = 64;
/// The longest wait for the connection and the acknowledgement in one attempt.
pub const ATTEMPT_LIMIT: Duration = Duration::from_secs(5);
/// The wait after the first failed attempt. It doubles after each attempt.
const FIRST_RETRY: Duration = Duration::from_millis(500);
/// The longest wait between attempts.
const LONGEST_RETRY: Duration = Duration::from_secs(5);
/// The host drops a message at this time after the commit.
const RETRY_LIMIT: Duration = Duration::from_secs(30);

/// One message with its subject and headers.
pub struct TopicMessage {
    pub id: uuid::Uuid,
    /// The app that publishes. An edge device has none.
    app: Option<AppName>,
    topic: EventTopic,
    subject: String,
    headers: HeaderMap,
    body: Bytes,
}

// The body and the header values stay out of debug output.
impl std::fmt::Debug for TopicMessage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TopicMessage")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl TopicMessage {
    /// Build a message with a new ID. `trace` holds the W3C fields of the publish span.
    pub(crate) fn new(
        app: &AppConfig,
        topic: EventTopic,
        depth: u32,
        trace: &http::HeaderMap,
        body: String,
    ) -> Self {
        let subject = wamn_event::topic_subject(
            &app.org,
            &app.project,
            &app.env,
            &wamn_event::TopicSource::App(app.app.clone()),
            &topic,
        );
        let trace = |name| trace.get(name).and_then(|value| value.to_str().ok());
        Self {
            app: Some(app.app.clone()),
            ..Self::with_subject(
                uuid::Uuid::now_v7(),
                subject,
                topic,
                depth,
                trace(TRACEPARENT),
                trace(TRACESTATE),
                body,
            )
        }
    }

    /// Build the message `id` for `subject`. The W3C trace fields are optional.
    pub fn with_subject(
        id: uuid::Uuid,
        subject: String,
        topic: EventTopic,
        depth: u32,
        traceparent: Option<&str>,
        tracestate: Option<&str>,
        body: String,
    ) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert(NATS_MESSAGE_ID, id.to_string());
        headers.insert(wamn_event::DEPTH_HEADER, depth.to_string());
        for (name, value) in [(TRACEPARENT, traceparent), (TRACESTATE, tracestate)] {
            if let Some(value) = value {
                headers.insert(name, value);
            }
        }
        Self {
            id,
            app: None,
            topic,
            subject,
            headers,
            body: body.into(),
        }
    }

    /// Build a saved message again from its [`headers`](Self::headers).
    ///
    /// None means that they are not the headers of a topic message.
    pub fn from_headers(
        subject: String,
        topic: EventTopic,
        saved: &[(String, String)],
        body: String,
    ) -> Option<Self> {
        let mut headers = HeaderMap::new();
        for (name, value) in saved {
            headers.insert(
                name.parse::<HeaderName>().ok()?,
                value.parse::<HeaderValue>().ok()?,
            );
        }
        let id = headers.get(NATS_MESSAGE_ID)?.as_str().parse().ok()?;
        headers
            .get(wamn_event::DEPTH_HEADER)?
            .as_str()
            .parse::<u32>()
            .ok()?;
        Some(Self {
            id,
            app: None,
            topic,
            subject,
            headers,
            body: body.into(),
        })
    }

    /// The complete NATS subject.
    pub fn subject(&self) -> &str {
        &self.subject
    }

    /// The headers by name.
    pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> {
        header_pairs(&self.headers)
    }

    /// Take the body without a copy.
    ///
    /// # Panics
    ///
    /// Never, because each message starts with a text body.
    pub fn into_body(self) -> String {
        String::from_utf8(self.body.into()).expect("the body of a topic message is text")
    }

    /// The bytes that count for the `max_payload` of the server.
    pub fn payload_size(&self) -> usize {
        payload_size(&self.headers, self.body.len())
    }

    /// Give the message to the connected client. After an error, NATS never gets it.
    ///
    /// # Errors
    ///
    /// Returns [`SendFailure::NotSent`] if the client is not connected or cannot take the message.
    pub async fn dispatch(
        &self,
        context: &Context,
        limit: Instant,
    ) -> Result<PublishAckFuture, SendFailure> {
        // The client keeps a publish while it is disconnected and sends it later.
        if context.client().connection_state() != State::Connected {
            return Err(SendFailure::NotSent("NATS is disconnected".into()));
        }
        let publish = context.publish_with_headers(
            self.subject.clone(),
            self.headers.clone(),
            self.body.clone(),
        );
        tokio::time::timeout_at(limit, publish)
            .await
            .map_err(|_| SendFailure::NotSent("the NATS client is full".into()))?
            .map_err(|error| SendFailure::NotSent(format!("NATS client: {}", error.kind())))
    }

    /// The bytes that count for the limits of the transaction and the host.
    pub(crate) fn size(&self) -> usize {
        self.subject.len() + self.payload_size()
    }
}

/// The bytes of a header block and a body that count for the `max_payload` of the server.
pub(crate) fn payload_size(headers: &HeaderMap, body: usize) -> usize {
    wamn_broker::publisher::header_block_size(header_pairs(headers)) + body
}

fn header_pairs(headers: &HeaderMap) -> impl Iterator<Item = (&str, &str)> {
    headers.iter().flat_map(|(name, values)| {
        values
            .iter()
            .map(move |value| (name.as_ref(), value.as_str()))
    })
}

/// Sends the messages of all applications on one host.
#[derive(Debug)]
pub struct TopicSender {
    connection: Arc<NativeConnection>,
    capacity: u32,
    free: Arc<Semaphore>,
}

impl TopicSender {
    /// Hold at most `capacity` bytes of messages, subjects and headers included.
    pub fn new(connection: Arc<NativeConnection>, capacity: u32) -> Self {
        Self {
            connection,
            capacity,
            free: Arc::new(Semaphore::new(capacity as usize)),
        }
    }

    pub(crate) fn max_payload(&self) -> usize {
        self.connection.max_payload()
    }

    /// Take the bytes of `message` until its drop. None means that the host holds too many.
    pub(crate) fn hold(&self, message: TopicMessage) -> Option<HeldMessage> {
        let size = u32::try_from(message.size()).ok()?;
        let bytes = Arc::clone(&self.free).try_acquire_many_owned(size).ok()?;
        Some(HeldMessage {
            message,
            connection: Arc::clone(&self.connection),
            _bytes: bytes,
        })
    }

    /// Wait until the host sent or dropped each message.
    pub async fn drain(&self) {
        // The semaphore never closes. The permits return at once.
        let _ = self.free.acquire_many(self.capacity).await;
    }
}

/// A message that uses bytes of the host limit until its drop.
#[derive(Debug)]
pub(crate) struct HeldMessage {
    message: TopicMessage,
    connection: Arc<NativeConnection>,
    _bytes: OwnedSemaphorePermit,
}

impl HeldMessage {
    /// Make one attempt and wait for the JetStream acknowledgement until `limit`.
    async fn send(&self, limit: Instant) -> Result<(), SendFailure> {
        let answer = self.dispatch(limit).await?;
        acknowledged(answer, limit).await
    }

    /// Connect if necessary and give the message to the client. After an error, NATS never gets it.
    pub(crate) async fn dispatch(&self, limit: Instant) -> Result<PublishAckFuture, SendFailure> {
        let context = tokio::time::timeout_at(limit, self.connection.context())
            .await
            .map_err(|_| SendFailure::NotSent("connect to NATS timed out".into()))?
            // The outer context names the failed step. The full error can name the server.
            .map_err(|error| SendFailure::NotSent(error.to_string()))?;
        self.message.dispatch(context, limit).await
    }
}

/// Wait for the answer of JetStream until `limit`.
///
/// # Errors
///
/// Returns why JetStream did not acknowledge the message.
pub async fn acknowledged(answer: PublishAckFuture, limit: Instant) -> Result<(), SendFailure> {
    tokio::time::timeout_at(limit, answer)
        .await
        .map_err(|_| SendFailure::NoAcknowledgement)?
        // An acknowledgement of a duplicate is also success.
        .map(drop)
        .map_err(|error| SendFailure::from(&error))
}

/// Why one attempt failed.
#[derive(Debug)]
pub enum SendFailure {
    /// The client did not take the message. The text names the step.
    NotSent(String),
    /// No JetStream server got the message.
    NoStream,
    /// JetStream refused the message.
    Refused(ErrorCode),
    /// The client took the message. JetStream can have stored it.
    NoAcknowledgement,
    NotAttempted,
    HostStopped,
}

impl From<&NatsError> for SendFailure {
    fn from(error: &NatsError) -> Self {
        let refusal = error
            .source()
            .and_then(|source| source.downcast_ref::<async_nats::jetstream::Error>());
        match (refusal, error.kind()) {
            (Some(refusal), _) => Self::Refused(refusal.error_code()),
            (None, PublishErrorKind::StreamNotFound) => Self::NoStream,
            _ => Self::NoAcknowledgement,
        }
    }
}

impl std::fmt::Display for SendFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSent(step) => formatter.write_str(step),
            Self::NoStream => formatter.write_str("no stream takes the subject"),
            Self::Refused(code) => write!(formatter, "JetStream error {}", code.0),
            Self::NoAcknowledgement => formatter.write_str("no acknowledgement"),
            Self::NotAttempted => formatter.write_str("no attempt before the retry limit"),
            Self::HostStopped => formatter.write_str("the host stopped"),
        }
    }
}

impl std::error::Error for SendFailure {}

impl SendFailure {
    pub(crate) fn outcome(&self) -> EffectOutcome {
        match self {
            Self::NotSent(_) | Self::NotAttempted => EffectOutcome::RefusedBeforeDispatch,
            Self::NoStream | Self::Refused(_) => EffectOutcome::Responded,
            Self::NoAcknowledgement => EffectOutcome::Timeout,
            Self::HostStopped => EffectOutcome::Cancelled,
        }
    }
}

/// The messages of one open transaction. None after the commit starts.
#[derive(Debug)]
pub(crate) struct TopicQueue(Mutex<Option<Queued>>);

#[derive(Debug, Default)]
struct Queued {
    messages: Vec<HeldMessage>,
    bytes: usize,
}

impl Default for TopicQueue {
    fn default() -> Self {
        Self(Mutex::new(Some(Queued::default())))
    }
}

impl TopicQueue {
    pub(crate) fn push(
        &self,
        message: TopicMessage,
        sender: &TopicSender,
    ) -> Result<(), PublishError> {
        let mut queued = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let queued = queued.as_mut().ok_or(PublishError::Unavailable)?;
        let bytes = queued.bytes + message.size();
        if bytes > TRANSACTION_BYTES {
            return Err(PublishError::TooLarge);
        }
        let held = sender.hold(message).ok_or(PublishError::Unavailable)?;
        queued.messages.push(held);
        queued.bytes = bytes;
        Ok(())
    }

    /// Refuse more messages and take the queued ones for the commit.
    pub(crate) fn close(&self) -> CommitMessages {
        let queued = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        CommitMessages(queued.unwrap_or_default().messages)
    }
}

/// The messages of a commit without a known outcome. A drop logs that they are lost.
#[derive(Debug)]
pub(crate) struct CommitMessages(Vec<HeldMessage>);

impl CommitMessages {
    /// Send the messages after a commit and drop them after a rollback.
    pub(crate) fn settle(mut self, result: &Result<(), CommitFailure>) {
        match result {
            Ok(()) => send_committed(std::mem::take(&mut self.0)),
            Err(CommitFailure::RolledBack(_)) => self.0.clear(),
            Err(CommitFailure::Uncertain(_)) => {}
        }
    }
}

impl Drop for CommitMessages {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            let ids: Vec<_> = self.0.iter().map(|held| held.message.id).collect();
            tracing::error!(
                message_ids = ?ids,
                "topic messages not sent because the commit outcome is unknown"
            );
        }
    }
}

/// Send in a task that does not depend on the request.
fn send_committed(messages: Vec<HeldMessage>) {
    if messages.is_empty() {
        return;
    }
    let committed = Instant::now();
    let messages: Vec<_> = messages.into_iter().map(Unsent::new).collect();
    // The bytes of the messages track the task. `drain` waits for them.
    tokio::spawn(async move {
        let attempts = Semaphore::new(PARALLEL_SENDS);
        join_all(
            messages
                .into_iter()
                .map(|message| message.send(committed, &attempts)),
        )
        .await;
    });
}

/// A committed message. A drop before its acknowledgement logs that it is lost.
struct Unsent {
    held: HeldMessage,
    cause: Option<SendFailure>,
}

impl Unsent {
    fn new(held: HeldMessage) -> Self {
        Self {
            held,
            cause: Some(SendFailure::HostStopped),
        }
    }

    async fn send(mut self, committed: Instant, attempts: &Semaphore) {
        self.cause = retry(committed, attempts, |limit| self.held.send(limit))
            .await
            .err();
    }
}

impl Drop for Unsent {
    fn drop(&mut self) {
        if let Some(cause) = &self.cause {
            let message = &self.held.message;
            tracing::error!(
                app = message.app.as_ref().map(tracing::field::display),
                topic = %message.topic,
                message_id = %message.id,
                %cause,
                "topic message lost"
            );
        }
    }
}

/// Repeat `attempt` until it succeeds or the retry limit ends. Give the last failure.
///
/// Each attempt uses one permit of `attempts`. The wait between attempts uses none.
async fn retry<F>(
    committed: Instant,
    attempts: &Semaphore,
    mut attempt: impl FnMut(Instant) -> F,
) -> Result<(), SendFailure>
where
    F: Future<Output = Result<(), SendFailure>>,
{
    let end = committed + RETRY_LIMIT;
    let mut wait = FIRST_RETRY;
    let mut failure = SendFailure::NotAttempted;
    loop {
        let permit = tokio::time::timeout_at(end, attempts.acquire()).await;
        if Instant::now() >= end {
            return Err(failure);
        }
        match attempt((Instant::now() + ATTEMPT_LIMIT).min(end)).await {
            Ok(()) => return Ok(()),
            Err(error) => failure = error,
        }
        drop(permit);
        tokio::time::sleep_until((Instant::now() + wait).min(end)).await;
        wait = (wait * 2).min(LONGEST_RETRY);
    }
}

#[cfg(test)]
mod tests;
