//! Read committed row changes into the environment event stream.
//! A transaction advances only after every broker acknowledgement settles.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, VecDeque, hash_map::Entry};
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::{FuturesUnordered, StreamExt as _};
use wamn_package::{PackageName, manifest::CONTROL_OWNED_RELATION_TABLES};
use wamn_registry::Triple;

use crate::{
    Causation, CdcIdentity, Envelope, Image, Op, SourceEvent, UnavailableColumn, msg_id, subject,
};

/// The changes captured by every CDC publication.
pub const CDC_PUBLISH: &str = "insert, update, delete";

/// How long JetStream retains CDC message IDs for deduplication.
pub const CDC_DUPLICATE_WINDOW: Duration = Duration::from_secs(120);

/// The event target and publish stall threshold for one reader.
#[derive(Debug)]
pub struct ReaderConfig {
    pub target: Triple,
    pub stall_threshold: Duration,
}

/// What a replication failure means for the reader.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionFate {
    Cancelled,
    CaptureGap,
    Fatal,
    Reopen,
}

/// A failure with its retry disposition and original cause.
#[derive(Debug)]
pub struct SessionFailure {
    pub fate: SessionFate,
    pub source: anyhow::Error,
}

impl SessionFailure {
    fn reopen(source: anyhow::Error) -> Self {
        Self {
            fate: SessionFate::Reopen,
            source,
        }
    }

    /// Stop capture when the reader cannot establish safe publish order.
    pub fn publish_order_gap(source: anyhow::Error) -> Self {
        Self {
            fate: SessionFate::CaptureGap,
            source: PublishOrderError { source }.into(),
        }
    }

    /// Whether retrying this session could publish past a gap in stream order.
    pub fn is_publish_order_gap(&self) -> bool {
        self.source.is::<PublishOrderError>()
    }
}

#[derive(Debug)]
struct PublishOrderError {
    source: anyhow::Error,
}

impl fmt::Display for PublishOrderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "CDC stream order could not be confirmed: {}",
            self.source
        )
    }
}

impl std::error::Error for PublishOrderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// The closed classification of a managed relation.
#[derive(Debug)]
pub enum RelationClassification {
    Entity {
        package_id: PackageName,
        entity_id: String,
    },
    Excluded {
        package_id: PackageName,
        relation_id: String,
    },
}

type RowImage = serde_json::Map<String, serde_json::Value>;

/// A change or progress frame from the replication source.
#[derive(Debug)]
pub enum ReplicationFrame<R> {
    Begin {
        txid: u32,
        commit_ts: chrono::DateTime<chrono::Utc>,
        commit_lsn: u64,
    },
    Commit {
        commit_lsn: u64,
        end_lsn: u64,
    },
    Row {
        op: Op,
        schema: Arc<str>,
        table: Arc<str>,
        relation_oid: u32,
        old: Option<R>,
        new: Option<R>,
        /// Columns marked as replica identity in the WAL relation frame.
        replica_key: Arc<[Arc<str>]>,
        unavailable: Vec<UnavailableColumn>,
    },
    Message {
        flags: u8,
        prefix: Arc<str>,
        content: Bytes,
    },
    Truncate {
        tables: Vec<Arc<str>>,
    },
    Keepalive {
        wal_end: u64,
    },
}

/// Read one replication session and submit its confirmed progress.
pub trait ReplicationInput {
    /// The input's raw row, decoded only after entity selection.
    type Row: Send;

    /// Return the next data or progress frame, or None on cancellation.
    fn next_frame(
        &mut self,
    ) -> impl Future<Output = Result<Option<ReplicationFrame<Self::Row>>, SessionFailure>> + Send;

    /// Look up one managed relation by its source schema and OID.
    fn relation_classification(
        &mut self,
        schema: &str,
        relation_oid: u32,
    ) -> impl Future<Output = Result<RelationClassification, SessionFailure>> + Send;

    /// Find primary key and generated identity columns before trimming a row.
    fn key_columns(
        &mut self,
        relation_oid: u32,
    ) -> impl Future<Output = Result<Vec<String>, SessionFailure>> + Send;

    /// Decode the selected row into the envelope's wire representation.
    fn decode_row(row: &Self::Row) -> Result<RowImage, SessionFailure>;

    /// Return the source system ID and the timeline that contains this commit.
    fn origin(&self, commit_lsn: u64) -> (u64, u32);

    fn confirmed_position(&self) -> u64;
    fn confirm(&mut self, position: u64);
}

/// The broker's position and duplicate status for one published event.
#[derive(Debug)]
pub struct Published {
    pub sequence: u64,
    pub duplicate: bool,
}

/// Send events and settle their broker acknowledgements separately.
pub trait EventPublisher: Sync {
    type Ack: Send;

    /// Maximum encoded body size after allowing for this message's headers.
    fn payload_limit(&self, id: &str, expected_last: u64, previous_id: Option<&str>) -> usize;

    /// Whether the broker refused the size of this message.
    fn is_payload_error(&self, error: &anyhow::Error) -> bool;

    /// Whether the broker refused the expected stream sequence.
    fn is_sequence_error(&self, error: &anyhow::Error) -> bool;

    /// Whether a duplicate-only publish was refused because the message ID was absent.
    fn is_predecessor_error(&self, error: &anyhow::Error) -> bool;

    /// Whether the broker is still processing the same message ID.
    fn is_duplicate_in_process(&self, error: &anyhow::Error) -> bool;

    /// Maximum body size with the headers of an atomic batch.
    fn batch_payload_limit(&self, id: &str) -> usize {
        self.payload_limit(id, u64::MAX, None)
    }

    /// Append events and a final control record at the expected stream position.
    fn publish_batch(
        &self,
        _events: &[PreparedEvent],
        _expected_last: u64,
    ) -> impl Future<Output = anyhow::Result<u64>> + Send {
        std::future::ready(Err(anyhow::anyhow!(
            "publisher does not support atomic batches"
        )))
    }

    /// Whether the broker explicitly rejected the entire atomic batch.
    fn is_batch_refusal(&self, _: &anyhow::Error) -> bool {
        false
    }

    /// Whether the broker no longer accepts publishes from this session.
    fn is_revoked(&self, _: &anyhow::Error) -> bool {
        false
    }

    /// Read the last sequence reported by the stream.
    fn last_sequence(&self) -> impl Future<Output = anyhow::Result<u64>> + Send;

    /// Submit one message without waiting for its server acknowledgement.
    fn send(
        &self,
        subject: &str,
        id: &str,
        payload: &Bytes,
        expected_last: u64,
        previous_id: Option<&str>,
    ) -> impl Future<Output = anyhow::Result<Self::Ack>> + Send;

    /// Settle one acknowledgement.
    fn settle(&self, ack: Self::Ack) -> impl Future<Output = anyhow::Result<Published>> + Send;
}

fn merge_relation_counts(committed: &mut BTreeMap<String, u64>, pending: BTreeMap<String, u64>) {
    for (identity, count) in pending {
        *committed.entry(identity).or_default() += count;
    }
}

/// Read causation from a transactional `Message` frame with the prefix `wamn.causation`.
/// PostgreSQL delivers transactional messages from committed transactions.
/// The reader logs and skips payloads that fail to parse as `Causation`.
fn parse_causation(flags: u8, prefix: &str, content: &[u8]) -> Option<Causation> {
    if flags & 1 == 0 || prefix != "wamn.causation" {
        return None;
    }
    match serde_json::from_slice::<Causation>(content) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::warn!(target: "wamn_cdc_reader", error = %e, "wamn.causation message did not parse as Causation — ignoring");
            None
        }
    }
}

/// A received TRUNCATE is reported and skipped.
const TRUNCATE_INCIDENT_EVENT: &str = "CDC_TRUNCATE_RECEIVED";

/// Metadata for one transaction in the replication stream.
///
/// PostgreSQL sends the commit position in `Begin` and the plugin emits
/// causation before any captured row.
struct Txn {
    txid: u32,
    commit_ts: chrono::DateTime<chrono::Utc>,
    commit_lsn: u64,
    system_id: u64,
    timeline: u32,
    causation: Option<Causation>,
    next_ordinal: u64,
    excluded_by_relation: BTreeMap<String, u64>,
}

/// Totals that the reader logs at the end of a replication session.
#[derive(Default)]
struct DrainSummary {
    commits: u64,
    published: u64,
    deduped: u64,
    duplicate_in_process: u64,
    /// TRUNCATE frames received this session. The declared publication carries
    /// none, so any count above zero is an operational incident.
    truncates: u64,
    excluded_by_relation: BTreeMap<String, u64>,
}

fn log_drain_summary(summary: &DrainSummary, ending: &str) {
    tracing::info!(
        target: "wamn::event_reader",
        commits = summary.commits,
        events_published = summary.published,
        deduped = summary.deduped,
        duplicate_in_process = summary.duplicate_in_process,
        truncates = summary.truncates,
        excluded_by_relation = ?summary.excluded_by_relation,
        ending,
        "drain summary"
    );
}

/// The result and productivity of one replication session.
#[derive(Debug)]
pub struct DrainOutcome {
    pub commits: u64,
    /// NATS replies that reported the message ID was already in process.
    pub duplicate_in_process: u64,
    pub result: Result<(), SessionFailure>,
}

/// Drain a session and confirm commits in order as their publishes settle.
/// The caller supplies the stop check and the interruptible retry timer.
pub async fn drain(
    input: &mut impl ReplicationInput,
    args: &ReaderConfig,
    publisher: &impl EventPublisher,
    is_stopping: &impl Fn() -> bool,
    wait_to_retry: &impl AsyncFn(Duration) -> bool,
    wait_for_stop: impl Future<Output = ()>,
) -> DrainOutcome {
    drain_session(
        input,
        args,
        publisher,
        is_stopping,
        wait_to_retry,
        wait_for_stop,
        PublishState::new(),
    )
    .await
}

/// The captured row already present in the broker before the current writer claimed it.
#[derive(Debug)]
pub struct ReplayEvent {
    pub identity: CdcIdentity,
    pub subject: String,
}

/// Retained events to verify against PostgreSQL before publishing.
#[derive(Debug, Default)]
pub struct ReplayPrefix {
    pub events: VecDeque<ReplayEvent>,
}

/// Match the retained stream suffix before sending any new row.
#[derive(Debug)]
pub struct ReplayCheck<'a> {
    pub writer_sequence: u64,
    pub prefix: ReplayPrefix,
    pub deadline: tokio::time::Instant,
    pub verified: &'a std::sync::atomic::AtomicBool,
}

/// Drain a replication session with stream ownership and a retained replay check.
pub async fn drain_checked(
    input: &mut impl ReplicationInput,
    args: &ReaderConfig,
    publisher: &impl EventPublisher,
    is_stopping: &impl Fn() -> bool,
    wait_to_retry: &impl AsyncFn(Duration) -> bool,
    wait_for_stop: impl Future<Output = ()>,
    check: ReplayCheck<'_>,
) -> DrainOutcome {
    let mut publish = PublishState::new();
    publish.sequence = Some(check.writer_sequence);
    publish.check = Some(check);
    publish.batch = Some(EventBatch::default());
    // Allocate the session future once so callers keep a small future.
    Box::pin(drain_session(
        input,
        args,
        publisher,
        is_stopping,
        wait_to_retry,
        wait_for_stop,
        publish,
    ))
    .await
}

async fn drain_session<'a>(
    input: &mut impl ReplicationInput,
    args: &ReaderConfig,
    publisher: &'a impl EventPublisher,
    is_stopping: &impl Fn() -> bool,
    wait_to_retry: &impl AsyncFn(Duration) -> bool,
    wait_for_stop: impl Future<Output = ()>,
    mut publish: PublishState<'a>,
) -> DrainOutcome {
    let mut summary = DrainSummary::default();
    let mut retry = Retry {
        is_stopping,
        wait: wait_to_retry,
        stall_threshold: args.stall_threshold,
        shutdown_deadline: None,
    };
    let result = drain_frames(
        input,
        args,
        publisher,
        &mut retry,
        wait_for_stop,
        &mut summary,
        &mut publish,
    )
    .await;
    let result = result.map_err(|error| {
        if publish.check.is_some() && matches!(error.fate, SessionFate::Fatal | SessionFate::Reopen)
        {
            SessionFailure::publish_order_gap(error.source)
        } else {
            error
        }
    });
    let result = match result {
        Ok(()) => Ok(()),
        Err(error) => inspect_shutdown_replies(
            publisher,
            &mut publish.pending,
            &mut summary.duplicate_in_process,
            retry
                .shutdown_deadline
                .unwrap_or_else(|| tokio::time::Instant::now() + SHUTDOWN_ACK_WAIT),
        )
        .await
        .and(Err(error)),
    };
    log_drain_summary(
        &summary,
        if result.is_ok() {
            "shutdown"
        } else {
            "severed"
        },
    );
    DrainOutcome {
        commits: summary.commits,
        duplicate_in_process: summary.duplicate_in_process,
        result,
    }
}

async fn drain_frames<'a, I: ReplicationInput>(
    input: &mut I,
    args: &ReaderConfig,
    publisher: &'a impl EventPublisher,
    retry: &mut Retry<'_, impl Fn() -> bool, impl AsyncFn(Duration) -> bool>,
    wait_for_stop: impl Future<Output = ()>,
    summary: &mut DrainSummary,
    publish: &mut PublishState<'a>,
) -> Result<(), SessionFailure> {
    let mut txn = None;
    let mut wait_for_stop = std::pin::pin!(wait_for_stop);
    // OIDs survive renames, so a resolution stays correct for this session.
    let mut relation_classifications: HashMap<u32, RelationClassification> = HashMap::new();
    let mut last_begin_lsn = None;
    let mut keepalive = None;
    loop {
        let check_deadline = if let Some(check) = &publish.check {
            if tokio::time::Instant::now() >= check.deadline {
                return Err(incomplete_replay());
            }
            if check.prefix.events.is_empty() {
                let check = publish.check.take().expect("completed replay check");
                publish.confirm_commits(input, summary);
                check
                    .verified
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                None
            } else {
                Some(check.deadline)
            }
        } else {
            None
        };
        if retry.shutdown_deadline.is_none() && (retry.is_stopping)() {
            retry.shutdown_deadline = Some(tokio::time::Instant::now() + SHUTDOWN_ACK_WAIT);
        }
        if let Some(batch) = &publish.batch {
            let count = if retry.shutdown_deadline.is_some() {
                batch.ready
            } else if batch.events.len() == MAX_BATCH_EVENTS {
                if batch.ready == 0 {
                    MAX_BATCH_EVENTS
                } else {
                    batch.ready
                }
            } else {
                0
            };
            if count > 0 {
                let flush = flush_batch(input, publisher, publish, retry, summary, count);
                let sent = match retry.shutdown_deadline {
                    Some(until) => tokio::time::timeout_at(until, flush)
                        .await
                        .unwrap_or(Ok(false)),
                    None => flush.await,
                }?;
                if !sent {
                    return Ok(());
                }
                continue;
            }
        }
        let batch_deadline = publish.batch.as_ref().and_then(|batch| batch.deadline);
        if let Some(wal_end) = keepalive
            && publish.pending.is_empty()
        {
            if retry.shutdown_deadline.is_none()
                && publish.check.is_none()
                && publish
                    .batch
                    .as_ref()
                    .is_none_or(|batch| batch.events.is_empty())
                && txn.is_none()
                && wal_end > input.confirmed_position()
            {
                input.confirm(wal_end);
            }
            keepalive = None;
        }
        let frame = if let Some(until) = retry.shutdown_deadline {
            if txn.is_none() && publish.pending.is_empty() {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(until) => {
                    return inspect_shutdown_replies(
                        publisher,
                        &mut publish.pending,
                        &mut summary.duplicate_in_process,
                        until,
                    ).await;
                },
                frame = input.next_frame(), if txn.is_some() => frame,
                received = next_reply(&mut publish.pending), if !publish.pending.is_empty() => {
                    let message = publish.pending.pop_front().expect("reply has a message");
                    let checked = check_original_reply(
                        publisher, &received, message.expected, &mut summary.duplicate_in_process,
                    );
                    match (checked, received) {
                        (Ok(()), Ok(ack)) => publish.acknowledge(input, summary, &message.msg, &ack),
                        (checked, received) => {
                            checked?;
                            if let Err(error) = received
                                && publisher.is_payload_error(&error)
                            {
                                return Err(payload_refusal(&message.msg, error));
                            }
                            return inspect_shutdown_replies(
                                publisher, &mut publish.pending, &mut summary.duplicate_in_process, until,
                            ).await;
                        }
                    }
                    continue;
                }
            }
        } else {
            tokio::select! {
                biased;
                () = &mut wait_for_stop => {
                    retry.shutdown_deadline = Some(tokio::time::Instant::now() + SHUTDOWN_ACK_WAIT);
                    continue;
                }
                () = wait_for_deadline(check_deadline) => return Err(incomplete_replay()),
                () = wait_for_deadline(batch_deadline) => {
                    let count = publish.batch.as_ref().expect("batch deadline").ready;
                    if !flush_batch(input, publisher, publish, retry, summary, count).await? {
                        return Ok(());
                    }
                    continue;
                }
                frame = wait_for("read replication frame", input.next_frame()),
                    if publish.can_read() && keepalive.is_none() => {
                    frame?
                },
                received = next_reply(&mut publish.pending), if !publish.pending.is_empty() => {
                    if settle_pending(publisher, publish, input, retry, summary, received).await? {
                        continue;
                    }
                    return Ok(());
                }
            }
        };
        let Some(frame) = frame? else {
            if publish.check.is_some()
                && retry.shutdown_deadline.is_none()
                && !(retry.is_stopping)()
            {
                return Err(incomplete_replay());
            }
            txn = None;
            retry
                .shutdown_deadline
                .get_or_insert_with(|| tokio::time::Instant::now() + SHUTDOWN_ACK_WAIT);
            continue;
        };
        if (retry.shutdown_deadline.is_some() || (retry.is_stopping)())
            && !matches!(
                frame,
                ReplicationFrame::Commit { .. } | ReplicationFrame::Keepalive { .. }
            )
        {
            // An unread row belongs to the next session. Only finish a commit
            // whose rows were already submitted.
            txn = None;
            continue;
        }
        let (op, old, new, schema, table, relation_oid, replica_key, unavailable) = match frame {
            ReplicationFrame::Begin {
                txid,
                commit_ts,
                commit_lsn,
            } => {
                if txn.is_some() || last_begin_lsn.is_some_and(|previous| commit_lsn <= previous) {
                    return Err(SessionFailure::reopen(anyhow::anyhow!(
                        "CDC stream repeated or interrupted a transaction"
                    )));
                }
                last_begin_lsn = Some(commit_lsn);
                let (system_id, timeline) = input.origin(commit_lsn);
                txn = Some(Txn {
                    txid,
                    commit_ts,
                    commit_lsn,
                    system_id,
                    timeline,
                    causation: None,
                    next_ordinal: 0,
                    excluded_by_relation: BTreeMap::new(),
                });
                continue;
            }
            ReplicationFrame::Commit {
                commit_lsn,
                end_lsn,
            } => {
                let Some(transaction) = txn.take() else {
                    return Err(SessionFailure::reopen(anyhow::anyhow!(
                        "Protocol parsing error: Commit outside a Begin frame"
                    )));
                };
                if commit_lsn != transaction.commit_lsn {
                    return Err(SessionFailure::reopen(anyhow::anyhow!(
                        "Protocol parsing error: Begin and Commit disagree on the commit position"
                    )));
                }
                if publish
                    .check
                    .as_ref()
                    .and_then(|check| check.prefix.events.front())
                    .is_some_and(|expected| expected.identity.commit_lsn <= commit_lsn)
                {
                    return Err(incomplete_replay());
                }
                publish.queue_commit(end_lsn, transaction);
                if publish.check.is_none() {
                    publish.confirm_commits(input, summary);
                }
                continue;
            }
            ReplicationFrame::Message {
                flags,
                prefix,
                content,
            } => {
                if let Some(causation) = parse_causation(flags, &prefix, &content) {
                    match txn.as_mut() {
                        Some(frame) if frame.next_ordinal != 0 || frame.causation.is_some() => {
                            tracing::warn!(
                                target: "wamn_cdc_reader",
                                txid = frame.txid,
                                "ignored late or repeated wamn.causation"
                            );
                        }
                        Some(frame) => frame.causation = Some(causation),
                        None => tracing::warn!(
                            target: "wamn_cdc_reader",
                            "ignored transactional wamn.causation outside Begin and Commit"
                        ),
                    }
                }
                continue;
            }
            ReplicationFrame::Row {
                op,
                old,
                new,
                schema,
                table,
                relation_oid,
                replica_key,
                unavailable,
            } => (
                op,
                old,
                new,
                schema,
                table,
                relation_oid,
                replica_key,
                unavailable,
            ),
            ReplicationFrame::Truncate { tables } => {
                // Count and report unexpected TRUNCATE frames. Publish events
                // only for inserts, updates, and deletes.
                summary.truncates += 1;
                tracing::error!(
                    target: "wamn::event_reader",
                    event = TRUNCATE_INCIDENT_EVENT,
                    ?tables,
                    truncates = summary.truncates,
                    "TRUNCATE received from a publication that declares none — \
                     operational incident, not published"
                );
                continue;
            }
            ReplicationFrame::Keepalive { wal_end } => {
                keepalive = Some(wal_end);
                continue;
            }
        };
        let Some(frame) = txn.as_mut() else {
            return Err(SessionFailure::reopen(anyhow::anyhow!(
                "Protocol parsing error: row event outside a Begin/Commit frame"
            )));
        };
        let ordinal = frame.next_ordinal;
        frame.next_ordinal += 1;
        if CONTROL_OWNED_RELATION_TABLES.contains(&table.as_ref()) {
            continue;
        }
        let classification = classify_relation(
            input,
            &mut relation_classifications,
            &schema,
            relation_oid,
            &table,
        );
        let classification = if let Some(deadline) = check_deadline {
            tokio::time::timeout_at(deadline, classification)
                .await
                .map_err(|_| incomplete_replay())??
        } else {
            classification.await?
        };
        match classification {
            RelationClassification::Entity {
                package_id,
                entity_id,
            } => {
                let identity = CdcIdentity {
                    system_id: frame.system_id,
                    timeline: frame.timeline,
                    commit_lsn: frame.commit_lsn,
                    row_ordinal: ordinal,
                };
                let subject = subject(
                    &args.target.org,
                    &args.target.project,
                    &args.target.env,
                    entity_id,
                    op,
                );
                if let Some(check) = &mut publish.check {
                    let expected = check
                        .prefix
                        .events
                        .pop_front()
                        .expect("pending replay event");
                    if expected.identity != identity || expected.subject != subject {
                        return Err(incomplete_replay());
                    }
                    continue;
                }
                let id = msg_id(&args.target.project, &args.target.env, &identity);
                if let Some(tail) = publish.replay_tail {
                    if (retry.is_stopping)() {
                        txn = None;
                        continue;
                    }
                    let expected = ExpectedAck {
                        last: publish.next_expected_last(),
                        order: AckOrder::ReplayThrough(tail),
                    };
                    let message = PreparedEvent {
                        subject,
                        id,
                        payload: Bytes::new(),
                        identity,
                    };
                    let sent = send_duplicate_probe(publisher, &message, tail).await;
                    publish.queue_publish(publisher, message, expected, sent);
                    continue;
                }
                let envelope = Envelope {
                    op,
                    old: old.map(|row| I::decode_row(&row)).transpose()?,
                    new: new.map(|row| I::decode_row(&row)).transpose()?,
                    unavailable,
                    package_id: package_id.clone(),
                    entity: entity_id.clone(),
                    table: table.to_string(),
                    identity,
                    txid: frame.txid,
                    commit_ts: frame.commit_ts,
                    causation: frame.causation.clone(),
                };
                let event = SourceEvent::Cdc(envelope);
                let mut message = PreparedEvent::new(&event, subject, id)?;
                if let Some(batch) = &mut publish.batch {
                    let limit = publisher.batch_payload_limit(&message.id);
                    if message.payload.len() > limit {
                        wait_for(
                            "trim event using relation keys",
                            trim_message(
                                input,
                                relation_oid,
                                event,
                                &mut message,
                                limit,
                                &replica_key,
                            ),
                        )
                        .await??;
                    }
                    if (retry.is_stopping)() {
                        txn = None;
                    } else {
                        batch.events.push(message);
                    }
                    continue;
                }
                let first_publish = publish.sequence.is_none();
                if first_publish {
                    publish.sequence = initial_sequence(publisher, retry, &message).await?;
                    if publish.sequence.is_none() {
                        return Ok(());
                    }
                }
                let (expected_last, limit) = loop {
                    let expected_last = publish.next_expected_last();
                    let previous_id = publish
                        .pending
                        .back()
                        .map(|pending| pending.msg.id.as_str());
                    let limit = publisher.payload_limit(&message.id, expected_last, previous_id);
                    if message.payload.len() <= limit || previous_id.is_none() {
                        break (expected_last, limit);
                    }
                    // Settle the predecessors before making an irreversible size decision.
                    let received = next_reply(&mut publish.pending).await;
                    if !settle_pending(publisher, publish, input, retry, summary, received).await? {
                        return Ok(());
                    }
                };
                let size_refusal = if message.payload.len() > limit {
                    match wait_for(
                        "trim event using relation keys",
                        trim_message(
                            input,
                            relation_oid,
                            event,
                            &mut message,
                            limit,
                            &replica_key,
                        ),
                    )
                    .await?
                    {
                        Ok(()) => None,
                        Err(error) if error.fate == SessionFate::Fatal => Some(error),
                        Err(error) => return Err(error),
                    }
                } else {
                    None
                };
                if first_publish && expected_last != 0 {
                    if (retry.is_stopping)() {
                        return Ok(());
                    }
                    let order = if size_refusal.is_some() {
                        AckOrder::ProbeReplayStart
                    } else {
                        AckOrder::FindReplayStart
                    };
                    match find_replay_start(
                        publisher, publish, input, retry, &message, summary, order,
                    )
                    .await?
                    {
                        Settlement::Acknowledged(_) => continue,
                        Settlement::Stopped => return Ok(()),
                        Settlement::Absent => {}
                    }
                }
                if let Some(error) = size_refusal {
                    return Err(error);
                }
                if (retry.is_stopping)() {
                    txn = None;
                    continue;
                }
                let sent = send(
                    publisher,
                    &message,
                    expected_last,
                    publish
                        .pending
                        .back()
                        .map(|pending| pending.msg.id.as_str()),
                )
                .await;
                publish.queue_publish(
                    publisher,
                    message,
                    ExpectedAck {
                        last: expected_last,
                        order: AckOrder::Next,
                    },
                    sent,
                );
            }
            RelationClassification::Excluded {
                package_id,
                relation_id,
            } => {
                let identity = format!("{package_id}::{relation_id}");
                *frame.excluded_by_relation.entry(identity).or_default() += 1;
            }
        }
    }
}

async fn wait_for_deadline(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

const WAIT_WARNING: Duration = Duration::from_secs(30);
const IO_LIMIT: Duration = Duration::from_secs(60);
const PUBLISH_RETRY_LIMIT: Duration = Duration::from_secs(300);
/// Maximum time to publish an atomic batch, including retries.
pub const ATOMIC_PUBLISH_LIMIT: Duration = PUBLISH_RETRY_LIMIT;

#[derive(Debug)]
struct WaitExpired {
    operation: &'static str,
}

impl fmt::Display for WaitExpired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CDC wait expired: {}", self.operation)
    }
}

impl std::error::Error for WaitExpired {}

impl From<WaitExpired> for SessionFailure {
    fn from(error: WaitExpired) -> Self {
        Self::reopen(error.into())
    }
}

async fn wait_for<T>(
    operation: &'static str,
    future: impl Future<Output = T>,
) -> Result<T, WaitExpired> {
    wait_for_limit(operation, IO_LIMIT, future).await
}

async fn wait_for_limit<T>(
    operation: &'static str,
    limit: Duration,
    future: impl Future<Output = T>,
) -> Result<T, WaitExpired> {
    let mut future = std::pin::pin!(future);
    let started = tokio::time::Instant::now();
    tokio::select! {
        biased;
        () = tokio::time::sleep_until(started + WAIT_WARNING) => {
            tracing::warn!(target: "wamn::event_reader", operation, "CDC wait exceeded 30 seconds");
        }
        result = &mut future => return Ok(result),
    }
    tokio::select! {
        biased;
        () = tokio::time::sleep_until(started + limit) => Err(WaitExpired { operation }),
        result = future => Ok(result),
    }
}

fn incomplete_replay() -> SessionFailure {
    SessionFailure::publish_order_gap(anyhow::anyhow!(
        "stored CDC events do not match the available WAL prefix"
    ))
}

async fn classify_relation<'a>(
    input: &mut impl ReplicationInput,
    cache: &'a mut HashMap<u32, RelationClassification>,
    schema: &str,
    relation_oid: u32,
    table: &str,
) -> Result<&'a RelationClassification, SessionFailure> {
    let classification = match cache.entry(relation_oid) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            let resolved = wait_for(
                "read relation classification",
                input.relation_classification(schema, relation_oid),
            )
            .await??;
            match &resolved {
                RelationClassification::Entity {
                    package_id,
                    entity_id,
                } => tracing::info!(
                    target: "wamn_cdc_reader",
                    %table,
                    relation_oid,
                    package_id = package_id.as_str(),
                    entity = entity_id.as_str(),
                    "entity resolved"
                ),
                RelationClassification::Excluded {
                    package_id,
                    relation_id,
                } => tracing::info!(
                    target: "wamn_cdc_reader",
                    %table,
                    relation_oid,
                    package_id = package_id.as_str(),
                    relation = relation_id.as_str(),
                    "CDC exclusion resolved"
                ),
            }
            entry.insert(resolved)
        }
    };
    Ok(classification)
}

const SHUTDOWN_ACK_WAIT: Duration = Duration::from_secs(15);

/// Bound retained payloads and outstanding publishes across transactions.
/// At Run 13's 10,320 to 14,700 events/s, 256 events represent 17 to 25 ms.
/// JetStream deduplicates by message age. This bound does not cover downtime,
/// delayed PostgreSQL feedback, or a transaction that takes over 120 s to publish.
pub const MAX_BATCH_EVENTS: usize = 256;

const BATCH_WAIT: Duration = Duration::from_millis(1);

/// One row event prepared for publication.
pub struct PreparedEvent {
    pub subject: String,
    pub id: String,
    pub payload: Bytes,
    pub identity: CdcIdentity,
}

impl fmt::Debug for PreparedEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedEvent")
            .field("subject", &self.subject)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl PreparedEvent {
    fn new(event: &SourceEvent, subject: String, id: String) -> Result<Self, SessionFailure> {
        let mut payload = Vec::new();
        encode(&mut payload, event)?;
        let SourceEvent::Cdc(envelope) = event;
        Ok(Self {
            subject,
            id,
            payload: payload.into(),
            identity: envelope.identity,
        })
    }
}

async fn trim_message(
    input: &mut impl ReplicationInput,
    relation_oid: u32,
    mut event: SourceEvent,
    message: &mut PreparedEvent,
    limit: usize,
    replica_key: &[Arc<str>],
) -> Result<(), SessionFailure> {
    let PreparedEvent {
        subject,
        id,
        payload,
        ..
    } = message;
    let original_size = payload.len();
    *payload = Bytes::new();
    let mut trimmed = Vec::new();
    let key_columns = input.key_columns(relation_oid).await?;
    let SourceEvent::Cdc(envelope) = &mut event;
    let unavailable_before = envelope.unavailable.len();
    let mut candidates = Vec::new();
    for (image, values) in [(Image::Old, &envelope.old), (Image::New, &envelope.new)] {
        let Some(values) = values else { continue };
        let start = candidates.len();
        for (column, value) in values {
            if column == "project_id"
                || replica_key.iter().any(|name| &**name == column)
                || key_columns.contains(column)
            {
                continue;
            }
            encode(&mut trimmed, value)?;
            candidates.push((Reverse(trimmed.len()), column.clone(), image));
        }
        candidates[start..].sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    }

    for (_, column, image) in candidates {
        let SourceEvent::Cdc(envelope) = &mut event;
        let values = match image {
            Image::Old => &mut envelope.old,
            Image::New => &mut envelope.new,
        };
        values
            .as_mut()
            .expect("trim candidates have an image")
            .remove(&column);
        envelope
            .unavailable
            .push(UnavailableColumn { image, column });
        encode(&mut trimmed, &event)?;
        if trimmed.len() <= limit {
            let SourceEvent::Cdc(envelope) = &event;
            tracing::warn!(
                target: "wamn::event_reader",
                %subject,
                %id,
                table = %envelope.table,
                omitted_columns = ?&envelope.unavailable[unavailable_before..],
                original_size,
                "CDC event trimmed to fit the broker payload limit"
            );
            trimmed.shrink_to_fit();
            *payload = trimmed.into();
            return Ok(());
        }
    }

    let SourceEvent::Cdc(envelope) = &event;
    Err(SessionFailure {
        fate: SessionFate::Fatal,
        source: anyhow::anyhow!(
            "CDC event {id} on {subject} for table {} needs {} bytes with only protected columns and envelope metadata. The body limit is {limit} bytes.",
            envelope.table,
            if trimmed.is_empty() {
                original_size
            } else {
                trimmed.len()
            }
        ),
    })
}

fn encode(payload: &mut Vec<u8>, value: &impl serde::Serialize) -> Result<(), SessionFailure> {
    payload.clear();
    serde_json::to_writer(payload, value).map_err(|error| {
        let message = format!("IO error: {error}");
        let source = std::io::Error::new(std::io::ErrorKind::InvalidData, error);
        SessionFailure::reopen(anyhow::Error::new(source).context(message))
    })
}

/// Ordered publishing state shared across all transactions in a session.
type Reply = anyhow::Result<Published>;
type PendingAck<'a> = Pin<Box<dyn Future<Output = Reply> + Send + 'a>>;

struct PendingPublish<'a> {
    msg: PreparedEvent,
    expected: ExpectedAck,
    ack: PendingAck<'a>,
}

struct PublishState<'a> {
    check: Option<ReplayCheck<'a>>,
    batch: Option<EventBatch>,
    sequence: Option<u64>,
    pending: VecDeque<PendingPublish<'a>>,
    commits: VecDeque<PendingCommit>,
    replay_tail: Option<u64>,
}

#[derive(Default)]
struct EventBatch {
    events: Vec<PreparedEvent>,
    // Only a full batch from a single transaction can pass this boundary.
    ready: usize,
    deadline: Option<tokio::time::Instant>,
}

struct PendingCommit {
    sequence: u64,
    end_lsn: u64,
    count: u64,
    excluded: BTreeMap<String, u64>,
}

impl<'a> PublishState<'a> {
    fn new() -> Self {
        Self {
            check: None,
            batch: None,
            sequence: None,
            pending: VecDeque::with_capacity(MAX_BATCH_EVENTS),
            commits: VecDeque::new(),
            replay_tail: None,
        }
    }

    fn next_expected_last(&self) -> u64 {
        self.sequence.unwrap_or_default()
            + self.pending.len() as u64
            + self
                .batch
                .as_ref()
                .map_or(0, |batch| batch.events.len() as u64)
    }

    fn can_read(&self) -> bool {
        self.pending.len() < MAX_BATCH_EVENTS
            && self
                .replay_tail
                .is_none_or(|tail| self.next_expected_last() < tail)
    }

    fn queue_publish<P: EventPublisher>(
        &mut self,
        publisher: &'a P,
        msg: PreparedEvent,
        expected: ExpectedAck,
        sent: anyhow::Result<P::Ack>,
    ) {
        self.pending.push_back(PendingPublish {
            msg,
            expected,
            ack: Box::pin(receive(publisher, sent)),
        });
    }

    fn queue_commit(&mut self, end_lsn: u64, txn: Txn) {
        if let Some(batch) = &mut self.batch
            && !batch.events.is_empty()
        {
            batch.ready = batch.events.len();
            batch
                .deadline
                .get_or_insert_with(|| tokio::time::Instant::now() + BATCH_WAIT);
        }
        let sequence = self.next_expected_last();
        // Transactions without captured rows share the same acknowledgement.
        if let Some(last) = self.commits.back_mut()
            && last.sequence == sequence
        {
            last.end_lsn = end_lsn;
            last.count += 1;
            merge_relation_counts(&mut last.excluded, txn.excluded_by_relation);
        } else {
            self.commits.push_back(PendingCommit {
                sequence,
                end_lsn,
                count: 1,
                excluded: txn.excluded_by_relation,
            });
        }
    }

    fn acknowledge(
        &mut self,
        input: &mut impl ReplicationInput,
        summary: &mut DrainSummary,
        msg: &PreparedEvent,
        ack: &Published,
    ) {
        self.sequence = Some(ack.sequence);
        if self.replay_tail == Some(ack.sequence) {
            self.replay_tail = None;
        }
        record_ack(summary, msg, ack);
        self.confirm_commits(input, summary);
    }

    fn confirm_commits(&mut self, input: &mut impl ReplicationInput, summary: &mut DrainSummary) {
        while self
            .commits
            .front()
            .is_some_and(|commit| commit.sequence <= self.sequence.unwrap_or_default())
        {
            let Some(commit) = self.commits.pop_front() else {
                break;
            };
            let has_exclusions = !commit.excluded.is_empty();
            merge_relation_counts(&mut summary.excluded_by_relation, commit.excluded);
            input.confirm(commit.end_lsn);
            summary.commits += commit.count;
            if has_exclusions {
                tracing::info!(
                    target: "wamn::event_reader",
                    excluded_by_relation = ?summary.excluded_by_relation,
                    "CDC exclusions committed"
                );
            }
        }
    }
}

async fn flush_batch(
    input: &mut impl ReplicationInput,
    publisher: &impl EventPublisher,
    state: &mut PublishState<'_>,
    retry: &Retry<'_, impl Fn() -> bool, impl AsyncFn(Duration) -> bool>,
    summary: &mut DrainSummary,
    count: usize,
) -> Result<bool, SessionFailure> {
    let batch = state.batch.as_mut().expect("batch publishing");
    let events = &batch.events[..count];
    let base = state.sequence.expect("writer sequence");
    let last = base + count as u64 + 1;
    let accepted = wait_for_limit(
        "publish and acknowledge atomic batch, including retries",
        ATOMIC_PUBLISH_LIMIT,
        publish_atomic_batch(publisher, retry, summary, events, base, last),
    )
    .await??;
    if !accepted {
        return Ok(false);
    }
    batch.events.drain(..count);
    batch.ready = batch.ready.saturating_sub(count);
    if batch.ready == 0 {
        batch.deadline = None;
    }
    state.sequence = Some(last);
    summary.published += count as u64;
    state.confirm_commits(input, summary);
    Ok(true)
}

async fn publish_atomic_batch(
    publisher: &impl EventPublisher,
    retry: &Retry<'_, impl Fn() -> bool, impl AsyncFn(Duration) -> bool>,
    summary: &mut DrainSummary,
    events: &[PreparedEvent],
    base: u64,
    last: u64,
) -> Result<bool, SessionFailure> {
    let first = &events[0];
    let mut delay = Duration::from_millis(500);
    let mut duplicate_conflicts = 0;
    loop {
        let error = match publisher.publish_batch(events, base).await {
            Ok(sequence) if sequence == last => return Ok(true),
            Ok(sequence) => {
                return Err(SessionFailure::publish_order_gap(anyhow::anyhow!(
                    "CDC batch ends at sequence {sequence}, expected {last}"
                )));
            }
            Err(error) if publisher.is_payload_error(&error) => {
                return Err(payload_refusal(first, error));
            }
            Err(error) => error,
        };
        if publisher.is_duplicate_in_process(&error) {
            log_duplicate_in_process(&mut summary.duplicate_in_process);
            duplicate_conflicts += 1;
            if duplicate_conflicts > DUPLICATE_IN_PROCESS_RETRIES {
                return Err(SessionFailure::reopen(error));
            }
        }
        if (retry.is_stopping)() || retry.pause(delay).await {
            return Ok(false);
        }
        if !publisher.is_batch_refusal(&error) {
            // A replacement compares retained events with WAL after an
            // uncertain reply. This writer issues no second batch.
            return Err(SessionFailure::reopen(
                error.context("resolve uncertain CDC batch commit"),
            ));
        }
        delay = (delay * 2).min(Duration::from_secs(10));
        match read_sequence(publisher).await {
            Ok(tail) if tail != base => {
                return Err(SessionFailure::publish_order_gap(error.context(format!(
                    "CDC stream reports sequence {tail}, expected {base}"
                ))));
            }
            Err(error) if publisher.is_revoked(&error) => {
                return Err(SessionFailure::reopen(error));
            }
            _ => {}
        }
        // Retrying uses the same expected position. Only one commit can win.
    }
}

fn record_ack(summary: &mut DrainSummary, msg: &PreparedEvent, ack: &Published) {
    summary.published += 1;
    if ack.duplicate {
        summary.deduped += 1;
        tracing::debug!(target: "wamn_cdc_reader", id = msg.id, "redelivery deduped by the stream");
    }
}

struct Retry<'a, Stop, Wait> {
    is_stopping: &'a Stop,
    wait: &'a Wait,
    stall_threshold: Duration,
    shutdown_deadline: Option<tokio::time::Instant>,
}

impl<Stop, Wait: AsyncFn(Duration) -> bool> Retry<'_, Stop, Wait> {
    async fn pause(&self, delay: Duration) -> bool {
        tokio::time::timeout(delay, (self.wait)(delay))
            .await
            .unwrap_or(false)
    }
}

#[derive(Default)]
struct PublishStall {
    first_failure: Option<tokio::time::Instant>,
    retries: u64,
    reported: bool,
    checked_tail: Option<u64>,
}

impl PublishStall {
    fn report(
        &mut self,
        subject: &str,
        id: &str,
        error: &anyhow::Error,
        threshold: Duration,
    ) -> Result<(), SessionFailure> {
        self.retries += 1;
        let elapsed = self
            .first_failure
            .get_or_insert_with(tokio::time::Instant::now)
            .elapsed();
        if !self.reported {
            report_retry(subject, id, error, self.retries, elapsed, threshold);
            self.reported = elapsed >= threshold;
        }
        if elapsed >= PUBLISH_RETRY_LIMIT {
            return Err(SessionFailure::reopen(anyhow::anyhow!(
                "CDC publish retries expired after {elapsed:?}"
            )));
        }
        Ok(())
    }

    fn recovered(&self) {
        if let Some(first_failure) = self.first_failure.filter(|_| self.reported) {
            tracing::info!(
                target: "wamn::event_reader",
                event = "CDC_PUBLISH_RECOVERED",
                publish_retries = self.retries,
                publish_stall_seconds = first_failure.elapsed().as_secs(),
                "JetStream publish recovered"
            );
        }
    }
}

/// Five waits at the existing 500 ms exponential backoff total 15.5 seconds.
const DUPLICATE_IN_PROCESS_RETRIES: u64 = 5;

async fn send<P: EventPublisher>(
    publisher: &P,
    msg: &PreparedEvent,
    expected_last: u64,
    previous_id: Option<&str>,
) -> anyhow::Result<P::Ack> {
    wait_for(
        "send event",
        publisher.send(
            &msg.subject,
            &msg.id,
            &msg.payload,
            expected_last,
            previous_id,
        ),
    )
    .await?
}

// An ID outside the CDC message ID format. This header prevents a probe from
// appending even if NATS has already expired the requested duplicate ID.
const DUPLICATE_PROBE_PREDECESSOR: &str = "wamn-cdc-duplicate-probe";

async fn next_reply(pending: &mut VecDeque<PendingPublish<'_>>) -> Reply {
    pending
        .front_mut()
        .expect("pending publish")
        .ack
        .as_mut()
        .await
}

async fn inspect_shutdown_replies(
    publisher: &impl EventPublisher,
    pending: &mut VecDeque<PendingPublish<'_>>,
    duplicates: &mut u64,
    until: tokio::time::Instant,
) -> Result<(), SessionFailure> {
    let mut replies: FuturesUnordered<_> = pending
        .drain(..)
        .map(|message| async move { (message.expected, message.ack.await) })
        .collect();
    let mut gap = None;
    loop {
        let reply = tokio::select! {
            biased;
            reply = replies.next() => reply,
            () = tokio::time::sleep_until(until) => None,
        };
        let Some((expected, reply)) = reply else {
            break;
        };
        if let Err(error) = check_original_reply(publisher, &reply, expected, duplicates) {
            gap.get_or_insert(error);
        }
    }
    gap.map_or(Ok(()), Err)
}

fn check_original_reply(
    publisher: &impl EventPublisher,
    reply: &Reply,
    expected: ExpectedAck,
    duplicates: &mut u64,
) -> Result<(), SessionFailure> {
    match reply {
        Ok(ack) if !expected.accepts(ack) => {
            Err(SessionFailure::publish_order_gap(anyhow::anyhow!(
                "unexpected publish acknowledgement after sequence {}: sequence {}, duplicate {}",
                expected.last,
                ack.sequence,
                ack.duplicate
            )))
        }
        Err(error) if publisher.is_duplicate_in_process(error) => {
            log_duplicate_in_process(duplicates);
            Ok(())
        }
        Err(error)
            if matches!(expected.order, AckOrder::ReplayThrough(_))
                && publisher.is_predecessor_error(error) =>
        {
            Err(SessionFailure::publish_order_gap(anyhow::anyhow!(
                "stream advanced without the expected CDC message ID at sequence {}: {error:#}",
                expected.last + 1
            )))
        }
        _ => Ok(()),
    }
}

fn log_duplicate_in_process(duplicates: &mut u64) {
    *duplicates += 1;
    tracing::warn!(
        target: "wamn::event_reader",
        event = "CDC_PUBLISH_DUPLICATE_IN_PROCESS",
        "JetStream returned error 10158"
    );
}

fn payload_refusal(msg: &PreparedEvent, error: anyhow::Error) -> SessionFailure {
    SessionFailure {
        fate: SessionFate::Fatal,
        source: error.context(format!(
            "broker refused CDC event {} on {} due to its size",
            msg.id, msg.subject
        )),
    }
}

async fn initial_sequence(
    publisher: &impl EventPublisher,
    retry: &Retry<'_, impl Fn() -> bool, impl AsyncFn(Duration) -> bool>,
    msg: &PreparedEvent,
) -> Result<Option<u64>, SessionFailure> {
    let mut delay = Duration::from_millis(500);
    let mut stall = PublishStall::default();
    while !(retry.is_stopping)() {
        match read_sequence(publisher).await {
            Ok(tail) => {
                stall.recovered();
                return Ok(Some(tail));
            }
            Err(error) => stall.report(
                &msg.subject,
                &msg.id,
                &error.context("read CDC stream position"),
                retry.stall_threshold,
            )?,
        }
        if retry.pause(delay).await {
            break;
        }
        delay = (delay * 2).min(Duration::from_secs(10));
    }
    Ok(None)
}

async fn read_sequence(publisher: &impl EventPublisher) -> anyhow::Result<u64> {
    wait_for("read CDC stream sequence", publisher.last_sequence()).await?
}

#[derive(Clone, Copy)]
enum AckOrder {
    Next,
    FindReplayStart,
    ProbeReplayStart,
    ReplayThrough(u64),
}

enum Settlement {
    Acknowledged(Published),
    Absent,
    Stopped,
}

#[derive(Clone, Copy)]
struct ExpectedAck {
    last: u64,
    order: AckOrder,
}

impl ExpectedAck {
    fn accepts(self, ack: &Published) -> bool {
        match self.order {
            AckOrder::FindReplayStart | AckOrder::ProbeReplayStart if ack.duplicate => {
                (1..=self.last + 1).contains(&ack.sequence)
            }
            AckOrder::ProbeReplayStart => false,
            AckOrder::ReplayThrough(_) => ack.duplicate && ack.sequence == self.last + 1,
            _ => ack.sequence == self.last + 1,
        }
    }
}

async fn find_replay_start(
    publisher: &impl EventPublisher,
    state: &mut PublishState<'_>,
    input: &mut impl ReplicationInput,
    retry: &Retry<'_, impl Fn() -> bool, impl AsyncFn(Duration) -> bool>,
    msg: &PreparedEvent,
    summary: &mut DrainSummary,
    order: AckOrder,
) -> Result<Settlement, SessionFailure> {
    let last = state.sequence.expect("initialized sequence");
    let sent = if matches!(order, AckOrder::ProbeReplayStart) {
        send_duplicate_probe(publisher, msg, last).await
    } else {
        // A duplicate identifies where replay starts. A new event can append to the tail.
        send(publisher, msg, last, None).await
    };
    let reply = receive(publisher, sent).await;
    if reply
        .as_ref()
        .is_err_and(|error| publisher.is_duplicate_in_process(error))
    {
        log_duplicate_in_process(&mut summary.duplicate_in_process);
    }
    let mut stall = PublishStall::default();
    let settled = settle_message(
        publisher,
        msg,
        reply,
        ExpectedAck { last, order },
        retry,
        &mut stall,
        &mut summary.duplicate_in_process,
    )
    .await?;
    if let Settlement::Acknowledged(ack) = &settled {
        state.replay_tail = (ack.sequence < last).then_some(last);
        state.acknowledge(input, summary, msg, ack);
        stall.recovered();
    }
    Ok(settled)
}

async fn send_duplicate_probe<P: EventPublisher>(
    publisher: &P,
    msg: &PreparedEvent,
    tail: u64,
) -> anyhow::Result<P::Ack> {
    // A single replica checks sequence before duplicate IDs. The current tail
    // allows a duplicate ack, and an impossible predecessor prevents a write.
    wait_for(
        "send replay probe",
        publisher.send(
            &msg.subject,
            &msg.id,
            &Bytes::new(),
            tail,
            Some(DUPLICATE_PROBE_PREDECESSOR),
        ),
    )
    .await?
}

async fn settle_pending(
    publisher: &impl EventPublisher,
    state: &mut PublishState<'_>,
    input: &mut impl ReplicationInput,
    retry: &Retry<'_, impl Fn() -> bool, impl AsyncFn(Duration) -> bool>,
    summary: &mut DrainSummary,
    received: Reply,
) -> Result<bool, SessionFailure> {
    let first = state.pending.pop_front().expect("reply has a message");
    let mut gap = check_original_reply(
        publisher,
        &received,
        first.expected,
        &mut summary.duplicate_in_process,
    )
    .err();
    if gap.is_none()
        && let Ok(ack) = received
    {
        state.acknowledge(input, summary, &first.msg, &ack);
        return Ok(true);
    }
    // Check the old replies before making new sends. A later accepted
    // publish can reveal a gap even if the first failure is retryable.
    let original_replies = futures_util::future::join_all(
        state.pending.iter_mut().map(|pending| pending.ack.as_mut()),
    )
    .await;
    let mut replies = VecDeque::with_capacity(state.pending.len() + 1);
    replies.push_back((first, received));
    for (pending, reply) in state.pending.drain(..).zip(original_replies) {
        if let Err(error) = check_original_reply(
            publisher,
            &reply,
            pending.expected,
            &mut summary.duplicate_in_process,
        ) {
            gap.get_or_insert(error);
        }
        replies.push_back((pending, reply));
    }
    if let Some(gap) = gap {
        return Err(gap);
    }

    let mut stall = PublishStall::default();
    let mut first = true;
    while let Some((pending, mut reply)) = replies.pop_front() {
        if (retry.is_stopping)() {
            return Ok(false);
        }
        // The recovered predecessor now occupies its expected sequence.
        // Retry a refused successor without waiting for the same failure again.
        if !first
            && matches!(pending.expected.order, AckOrder::Next)
            && reply.as_ref().is_err_and(|error| {
                publisher.is_sequence_error(error) || publisher.is_predecessor_error(error)
            })
        {
            let sent = send(publisher, &pending.msg, pending.expected.last, None).await;
            reply = receive(publisher, sent).await;
            if reply
                .as_ref()
                .is_err_and(|error| publisher.is_duplicate_in_process(error))
            {
                log_duplicate_in_process(&mut summary.duplicate_in_process);
            }
        }
        let Settlement::Acknowledged(ack) = settle_message(
            publisher,
            &pending.msg,
            reply,
            pending.expected,
            retry,
            &mut stall,
            &mut summary.duplicate_in_process,
        )
        .await?
        else {
            return Ok(false);
        };
        state.acknowledge(input, summary, &pending.msg, &ack);
        if first && let Some(tail) = stall.checked_tail {
            probe_stored_prefix(publisher, &mut replies, tail, summary).await;
        }
        first = false;
    }
    stall.recovered();
    Ok(true)
}

async fn probe_stored_prefix(
    publisher: &impl EventPublisher,
    replies: &mut VecDeque<(PendingPublish<'_>, Reply)>,
    tail: u64,
    summary: &mut DrainSummary,
) {
    futures_util::future::join_all(
        replies
            .iter_mut()
            .take_while(|(message, _)| message.expected.last < tail)
            .filter(|(_, reply)| reply.is_err())
            .map(|(message, reply)| async {
                message.expected.order = AckOrder::ReplayThrough(tail);
                let sent = send_duplicate_probe(publisher, &message.msg, tail).await;
                *reply = receive(publisher, sent).await;
            }),
    )
    .await;
    for (message, reply) in replies
        .iter()
        .take_while(|(message, _)| message.expected.last < tail)
    {
        if matches!(message.expected.order, AckOrder::ReplayThrough(_))
            && reply
                .as_ref()
                .is_err_and(|error| publisher.is_duplicate_in_process(error))
        {
            log_duplicate_in_process(&mut summary.duplicate_in_process);
        }
    }
}

async fn receive<P: EventPublisher>(
    publisher: &P,
    sent: anyhow::Result<P::Ack>,
) -> anyhow::Result<Published> {
    wait_for("acknowledge event", publisher.settle(sent?)).await?
}

async fn settle_message<P: EventPublisher>(
    publisher: &P,
    msg: &PreparedEvent,
    mut received: anyhow::Result<Published>,
    expected: ExpectedAck,
    retry: &Retry<'_, impl Fn() -> bool, impl AsyncFn(Duration) -> bool>,
    stall: &mut PublishStall,
    duplicates: &mut u64,
) -> Result<Settlement, SessionFailure> {
    let mut duplicate_in_process = 0;
    let mut delay = Duration::from_millis(500);
    let probe_start = matches!(expected.order, AckOrder::ProbeReplayStart);
    let mut probing = probe_start || matches!(expected.order, AckOrder::ReplayThrough(_));
    let mut original = true;
    loop {
        let error = match received {
            Ok(ack) => {
                if !expected.accepts(&ack) {
                    return Err(SessionFailure::publish_order_gap(anyhow::anyhow!(
                        "expected publish acknowledgement after sequence {}, got {}",
                        expected.last,
                        ack.sequence
                    )));
                }
                return Ok(Settlement::Acknowledged(ack));
            }
            Err(error) => error,
        };
        if publisher.is_revoked(&error) {
            return Err(SessionFailure::reopen(error));
        }
        if publisher.is_payload_error(&error) {
            return Err(payload_refusal(msg, error));
        }
        let in_process = publisher.is_duplicate_in_process(&error);
        if in_process {
            duplicate_in_process += 1;
            if !original {
                log_duplicate_in_process(duplicates);
            }
            if duplicate_in_process > DUPLICATE_IN_PROCESS_RETRIES {
                return Err(SessionFailure::publish_order_gap(error));
            }
        }

        if probing && publisher.is_predecessor_error(&error) {
            if probe_start {
                return Ok(Settlement::Absent);
            }
            return Err(SessionFailure::publish_order_gap(
                error.context("stream advanced without the expected CDC message ID"),
            ));
        }
        // The first retry in this batch already waited for the original failures.
        let shared_wait = original && stall.first_failure.is_some() && !in_process;
        original = false;
        stall.report(&msg.subject, &msg.id, &error, retry.stall_threshold)?;
        if (!shared_wait && retry.pause(delay).await) || (retry.is_stopping)() {
            return Ok(Settlement::Stopped);
        }
        if !shared_wait {
            delay = (delay * 2).min(Duration::from_secs(10));
        }

        let minimum = match expected.order {
            AckOrder::ReplayThrough(tail) => tail,
            _ => expected.last,
        };
        let observed_tail = read_sequence(publisher).await;
        if let Ok(tail) = &observed_tail {
            stall.checked_tail = Some(*tail);
        }
        received = match observed_tail {
            Ok(last) if last < minimum => {
                return Err(SessionFailure::publish_order_gap(error.context(format!(
                    "stream reports last sequence {last}, expected at least {minimum}"
                ))));
            }
            Ok(last) if probe_start || last > expected.last => {
                probing = true;
                let sent = send_duplicate_probe(publisher, msg, last).await;
                receive(publisher, sent).await
            }
            Ok(_) => {
                probing = false;
                let sent = send(publisher, msg, expected.last, None).await;
                receive(publisher, sent).await
            }
            Err(error) => {
                probing = false;
                Err(error)
            }
        };
    }
}

fn report_retry(
    subject: &str,
    id: &str,
    error: &anyhow::Error,
    retries: u64,
    stall: Duration,
    threshold: Duration,
) {
    if stall < threshold {
        tracing::warn!(
            target: "wamn::event_reader",
            subject,
            id,
            publish_retries = retries,
            publish_stall_seconds = stall.as_secs(),
            error = %format_args!("{error:#}"),
            "Publish unacknowledged. The reader holds the LSN and retries from the first unacknowledged row."
        );
    } else {
        tracing::error!(
            target: "wamn::event_reader",
            event = "CDC_PUBLISH_STALLED",
            subject,
            id,
            publish_retries = retries,
            publish_stall_seconds = stall.as_secs(),
            error = %format_args!("{error:#}"),
            "JetStream publish stalled. The reader holds the replication position and PostgreSQL retains WAL. \
             Restore JetStream publishing and preserve the slot."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{poll_fn, ready};
    use std::pin::pin;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
    use std::task::{Context, Poll, Waker};

    const UNAVAILABLE_RELATION: u32 = u32::MAX;
    const UNMAPPED_RELATION: u32 = u32::MAX - 1;

    struct LateFrame<'a> {
        receiver: &'a mut tokio::sync::oneshot::Receiver<ReplicationFrame<RowImage>>,
        server_confirmed: Option<&'a AtomicU64>,
    }

    struct Input<'a> {
        frames: VecDeque<ReplicationFrame<RowImage>>,
        confirmed: &'a AtomicU64,
        hold_open: bool,
        late_frame: Option<LateFrame<'a>>,
    }

    impl ReplicationInput for Input<'_> {
        type Row = RowImage;

        fn next_frame(
            &mut self,
        ) -> impl Future<Output = Result<Option<ReplicationFrame<Self::Row>>, SessionFailure>> + Send
        {
            poll_fn(|cx| match self.frames.pop_front() {
                None if self.late_frame.is_some() => {
                    let late = self.late_frame.as_mut().unwrap();
                    let result = std::task::ready!(Pin::new(&mut *late.receiver).poll(cx));
                    if let (Ok(ReplicationFrame::Keepalive { .. }), Some(position)) =
                        (&result, late.server_confirmed)
                    {
                        position.store(self.confirmed.load(Relaxed), Relaxed);
                    }
                    self.late_frame = None;
                    Poll::Ready(
                        result
                            .map(Some)
                            .map_err(|error| SessionFailure::reopen(error.into())),
                    )
                }
                None if self.hold_open => Poll::Pending,
                frame => Poll::Ready(Ok(frame)),
            })
        }

        fn relation_classification(
            &mut self,
            _: &str,
            oid: u32,
        ) -> impl Future<Output = Result<RelationClassification, SessionFailure>> + Send {
            ready(if oid == UNMAPPED_RELATION {
                Err(SessionFailure {
                    fate: SessionFate::Fatal,
                    source: anyhow::anyhow!("relation mapping is missing"),
                })
            } else if oid == UNAVAILABLE_RELATION {
                Err(SessionFailure::reopen(anyhow::anyhow!(
                    "relation lookup failed"
                )))
            } else {
                Ok(RelationClassification::Entity {
                    package_id: "orders".parse().unwrap(),
                    entity_id: "order".into(),
                })
            })
        }

        fn key_columns(
            &mut self,
            _: u32,
        ) -> impl Future<Output = Result<Vec<String>, SessionFailure>> + Send {
            ready(Ok(vec!["id".into(), "serial".into()]))
        }

        fn decode_row(row: &Self::Row) -> Result<RowImage, SessionFailure> {
            Ok(row.clone())
        }

        fn origin(&self, _: u64) -> (u64, u32) {
            (1, 1)
        }

        fn confirmed_position(&self) -> u64 {
            self.confirmed.load(Relaxed)
        }

        fn confirm(&mut self, position: u64) {
            self.confirmed.store(position, Relaxed);
        }
    }

    async fn drain(
        input: &mut impl ReplicationInput,
        config: &ReaderConfig,
        publisher: &impl EventPublisher,
        is_stopping: &impl Fn() -> bool,
        wait: &impl AsyncFn(Duration) -> bool,
    ) -> DrainOutcome {
        super::drain(
            input,
            config,
            publisher,
            is_stopping,
            wait,
            std::future::pending(),
        )
        .await
    }

    #[derive(Default)]
    struct Publisher {
        sent: Mutex<Vec<SentRow>>,
        batches: Mutex<Vec<(u64, usize)>>,
        ack_through: Option<AtomicU64>,
        delayed_ack: Option<(u64, Duration)>,
        reply_delay: Option<Duration>,
        probe_delay: Option<Duration>,
        batch_replies: Mutex<VecDeque<(Duration, bool)>>,
        ack_script: Mutex<VecDeque<(u64, anyhow::Result<Published>)>>,
        stream_tail: AtomicU64,
        info_reads: AtomicUsize,
        refuse_payload: bool,
        pipelined_payload_limit: Option<usize>,
        single_digit_payload_limit: Option<usize>,
    }

    struct SentRow {
        ordinal: u64,
        sequence: u64,
        causation: Option<Causation>,
        payload_len: usize,
    }

    const PAYLOAD_LIMIT: usize = 1024 * 1024;
    const IN_PROCESS: &str = "duplicate message ID in process";
    const WRONG_LAST: &str = "wrong last sequence";

    impl EventPublisher for Publisher {
        type Ack = (u64, Option<tokio::time::Instant>, bool);

        fn payload_limit(&self, _: &str, last: u64, previous: Option<&str>) -> usize {
            if let Some(limit) = self.single_digit_payload_limit {
                return limit - usize::from(last >= 10);
            }
            previous
                .and(self.pipelined_payload_limit)
                .unwrap_or(PAYLOAD_LIMIT)
        }

        fn is_payload_error(&self, _: &anyhow::Error) -> bool {
            self.refuse_payload
        }

        fn is_sequence_error(&self, error: &anyhow::Error) -> bool {
            error.to_string() == WRONG_LAST
        }

        fn is_predecessor_error(&self, error: &anyhow::Error) -> bool {
            error.to_string() == WRONG_LAST
        }

        fn is_duplicate_in_process(&self, error: &anyhow::Error) -> bool {
            error.to_string() == IN_PROCESS
        }

        fn is_batch_refusal(&self, error: &anyhow::Error) -> bool {
            self.is_sequence_error(error)
        }

        fn last_sequence(&self) -> impl Future<Output = anyhow::Result<u64>> + Send {
            self.info_reads.fetch_add(1, Relaxed);
            ready(Ok(self.stream_tail.load(Relaxed)))
        }

        fn send(
            &self,
            _: &str,
            id: &str,
            payload: &Bytes,
            expected_last: u64,
            previous: Option<&str>,
        ) -> impl Future<Output = anyhow::Result<Self::Ack>> + Send {
            assert!(payload.len() <= self.payload_limit(id, expected_last, previous));
            let (_, ordinal) = id.rsplit_once(':').unwrap();
            let causation = if payload.is_empty() {
                None
            } else {
                let SourceEvent::Cdc(event) = SourceEvent::decode(payload).unwrap();
                event.causation
            };
            let sequence = expected_last + 1;
            self.sent.lock().unwrap().push(SentRow {
                ordinal: ordinal.parse().unwrap(),
                sequence,
                causation,
                payload_len: payload.len(),
            });
            ready(if self.refuse_payload {
                Err(anyhow::anyhow!("payload refused"))
            } else {
                Ok((
                    sequence,
                    self.reply_delay
                        .map(|delay| tokio::time::Instant::now() + delay),
                    payload.is_empty(),
                ))
            })
        }

        async fn publish_batch(
            &self,
            events: &[PreparedEvent],
            expected_last: u64,
        ) -> anyhow::Result<u64> {
            let last = expected_last + events.len() as u64 + 1;
            self.batches
                .lock()
                .unwrap()
                .push((expected_last, events.len()));
            let scripted = self.batch_replies.lock().unwrap().pop_front();
            if let Some((delay, accepted)) = scripted {
                tokio::time::sleep(delay).await;
                return if accepted {
                    Ok(last)
                } else {
                    Err(anyhow::anyhow!(WRONG_LAST))
                };
            }
            poll_fn(|_| {
                if self
                    .ack_through
                    .as_ref()
                    .is_some_and(|ack| last > ack.load(Relaxed))
                {
                    Poll::Pending
                } else {
                    Poll::Ready(Ok(last))
                }
            })
            .await
        }

        async fn settle(&self, (sequence, arrival, probe): Self::Ack) -> anyhow::Result<Published> {
            if let Some(arrival) = arrival {
                tokio::time::sleep_until(arrival).await;
            }
            poll_fn(|_| {
                if self
                    .ack_through
                    .as_ref()
                    .is_some_and(|last| sequence > last.load(Relaxed))
                {
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
            .await;
            if let Some((delayed, delay)) = self.delayed_ack
                && sequence == delayed
            {
                tokio::time::sleep(delay).await;
            }
            let reply = {
                let mut script = self.ack_script.lock().unwrap();
                if script
                    .front()
                    .is_some_and(|(expected, _)| sequence == *expected)
                {
                    script.pop_front().unwrap().1
                } else {
                    self.stream_tail.fetch_max(sequence, Relaxed);
                    Ok(Published {
                        sequence,
                        duplicate: false,
                    })
                }
            };
            // The broker chooses the reply before the network delays delivery.
            if let Some(delay) = self.probe_delay.filter(|_| probe) {
                tokio::time::sleep(delay).await;
            }
            reply
        }
    }

    fn row() -> ReplicationFrame<RowImage> {
        ReplicationFrame::Row {
            op: Op::Insert,
            schema: "orders".into(),
            table: "orders".into(),
            relation_oid: 1,
            old: None,
            new: Some(RowImage::new()),
            replica_key: Arc::default(),
            unavailable: Vec::new(),
        }
    }

    fn begin(commit_lsn: u64) -> ReplicationFrame<RowImage> {
        ReplicationFrame::Begin {
            txid: 1,
            commit_ts: chrono::DateTime::UNIX_EPOCH,
            commit_lsn,
        }
    }

    fn reader_config() -> ReaderConfig {
        ReaderConfig {
            target: Triple::new(
                "acme".parse().unwrap(),
                "dev".parse().unwrap(),
                "orders".parse().unwrap(),
            ),
            stall_threshold: Duration::from_secs(30),
        }
    }

    fn commit(commit_lsn: u64) -> ReplicationFrame<RowImage> {
        ReplicationFrame::Commit {
            commit_lsn,
            end_lsn: commit_lsn + 1,
        }
    }

    fn transactions(count: u64) -> impl Iterator<Item = ReplicationFrame<RowImage>> {
        (0..count).flat_map(|index| {
            let lsn = 41 + index * 2;
            [begin(lsn), row(), commit(lsn)]
        })
    }

    #[tokio::test(start_paused = true)]
    async fn atomic_batches_confirm_complete_transactions_only() {
        let confirmed = AtomicU64::new(1);
        let mut frames = VecDeque::new();
        let transactions = [
            (41, MAX_BATCH_EVENTS - 1),
            (43, 2),
            (45, MAX_BATCH_EVENTS + 1),
        ];
        for (lsn, rows) in transactions {
            frames.push_back(begin(lsn));
            frames.extend(std::iter::repeat_with(row).take(rows));
            frames.push_back(commit(lsn));
        }
        let mut input = Input {
            frames,
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            ack_through: Some(AtomicU64::new(0)),
            ..Publisher::default()
        };
        let config = reader_config();
        let verified = std::sync::atomic::AtomicBool::new(false);
        let writer_sequence = 1;
        let check = ReplayCheck {
            writer_sequence,
            prefix: ReplayPrefix::default(),
            deadline: tokio::time::Instant::now() + Duration::from_secs(1),
            verified: &verified,
        };
        let mut reader = pin!(drain_checked(
            &mut input,
            &config,
            &publisher,
            &|| false,
            &async |_| panic!("all batches are accepted"),
            std::future::pending(),
            check
        ));
        let mut context = Context::from_waker(Waker::noop());
        let mut base = writer_sequence;
        let expected = [
            (transactions[0].1, 1),
            (transactions[1].1, transactions[0].0 + 1),
            (MAX_BATCH_EVENTS, transactions[1].0 + 1),
            (transactions[2].1 - MAX_BATCH_EVENTS, transactions[1].0 + 1),
        ];
        for (index, (count, position)) in expected.into_iter().enumerate() {
            assert!(reader.as_mut().poll(&mut context).is_pending());
            assert_eq!(publisher.batches.lock().unwrap()[index], (base, count));
            assert_eq!(confirmed.load(Relaxed), position);
            base += count as u64 + 1;
            publisher.ack_through.as_ref().unwrap().store(base, Relaxed);
        }
        let Poll::Ready(result) = reader.poll(&mut context) else {
            panic!("the final batch must complete");
        };
        result.result.unwrap();
        assert_eq!(confirmed.load(Relaxed), transactions[2].0 + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn atomic_batches_keep_publishing_when_feedback_needs_more_reads() {
        let confirmed = AtomicU64::new(1);
        let server_confirmed = AtomicU64::new(1);
        let mut frames = VecDeque::new();
        let commits = [41, 43, 45];
        let end = commits[2] + 1;
        for lsn in commits {
            frames.push_back(begin(lsn));
            frames.extend(std::iter::repeat_with(row).take(MAX_BATCH_EVENTS));
            frames.push_back(commit(lsn));
        }
        let (allow_feedback, mut keepalive) = tokio::sync::oneshot::channel();
        let mut input = Input {
            frames,
            confirmed: &confirmed,
            hold_open: false,
            late_frame: Some(LateFrame {
                receiver: &mut keepalive,
                server_confirmed: Some(&server_confirmed),
            }),
        };
        let publisher = Publisher::default();
        let verified = std::sync::atomic::AtomicBool::new(false);
        let check = ReplayCheck {
            writer_sequence: 1,
            prefix: ReplayPrefix::default(),
            deadline: tokio::time::Instant::now() + Duration::from_secs(1),
            verified: &verified,
        };
        let config = reader_config();
        let retry = async |delay| {
            tokio::time::sleep(delay).await;
            false
        };
        let mut reader = pin!(drain_checked(
            &mut input,
            &config,
            &publisher,
            &|| false,
            &retry,
            std::future::pending(),
            check,
        ));
        assert!(
            reader
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        // PostgreSQL still withholds the feedback frame when the third batch is published.
        assert_eq!(publisher.batches.lock().unwrap().len(), commits.len());
        assert_eq!(confirmed.load(Relaxed), end);
        assert_eq!(server_confirmed.load(Relaxed), 1);
        allow_feedback
            .send(ReplicationFrame::Keepalive { wal_end: end })
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), reader)
            .await
            .unwrap()
            .result
            .unwrap();
        assert_eq!(server_confirmed.load(Relaxed), end);
    }

    #[derive(Default)]
    struct WaitWarnings(AtomicUsize);

    impl tracing::Subscriber for WaitWarnings {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            metadata.target() == "wamn::event_reader"
                && *metadata.level() == tracing::Level::WARN
                && metadata.fields().field("operation").is_some()
        }

        fn event(&self, _: &tracing::Event<'_>) {
            self.0.fetch_add(1, Relaxed);
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            unreachable!("the subscriber only enables wait warnings")
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[tokio::test(start_paused = true)]
    async fn atomic_publish_warns_during_retries_and_rejects_acknowledgements_after_the_deadline() {
        let dispatch = tracing::Dispatch::new(WaitWarnings::default());
        let _subscriber = tracing::dispatcher::set_default(&dispatch);
        let warnings = &dispatch.downcast_ref::<WaitWarnings>().unwrap().0;
        for (refusals, succeeds) in [(3, true), (18, false)] {
            warnings.store(0, Relaxed);
            let confirmed = AtomicU64::new(1);
            let mut input = Input {
                frames: std::iter::once(begin(41))
                    .chain(std::iter::repeat_with(row).take(MAX_BATCH_EVENTS))
                    .chain([commit(41)])
                    .collect(),
                confirmed: &confirmed,
                hold_open: false,
                late_frame: None,
            };
            let publisher = Publisher {
                batch_replies: Mutex::new(
                    std::iter::repeat_n((Duration::from_millis(8200), false), refusals)
                        .chain([(Duration::from_secs(8), true)])
                        .collect(),
                ),
                stream_tail: AtomicU64::new(1),
                ..Publisher::default()
            };
            let config = reader_config();
            let verified = std::sync::atomic::AtomicBool::new(false);
            let started = tokio::time::Instant::now();
            let check = ReplayCheck {
                writer_sequence: 1,
                prefix: ReplayPrefix::default(),
                deadline: started + Duration::from_secs(1),
                verified: &verified,
            };
            let retry = async |delay| {
                tokio::time::sleep(delay).await;
                false
            };
            let mut reader = pin!(drain_checked(
                &mut input,
                &config,
                &publisher,
                &|| false,
                &retry,
                std::future::pending(),
                check,
            ));
            tokio::select! {
                _ = &mut reader => panic!("publish completed before the stall warning"),
                () = tokio::time::sleep(WAIT_WARNING + Duration::from_secs(1)) => {}
            }
            assert_eq!(warnings.load(Relaxed), 1);
            assert_eq!(confirmed.load(Relaxed), 1);
            let outcome = tokio::time::timeout_at(
                started + ATOMIC_PUBLISH_LIMIT + Duration::from_secs(1),
                reader,
            )
            .await
            .unwrap();
            assert_eq!(warnings.load(Relaxed), 1);
            if succeeds {
                outcome.result.unwrap();
                assert_eq!(confirmed.load(Relaxed), 42);
            } else {
                assert_eq!(outcome.result.unwrap_err().fate, SessionFate::Reopen);
                assert!(started.elapsed() >= ATOMIC_PUBLISH_LIMIT);
                assert_eq!(confirmed.load(Relaxed), 1);
            }
        }
    }

    #[tokio::test]
    async fn later_transactions_publish_before_the_first_ack_and_confirm_in_order() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(3)
                .chain([ReplicationFrame::Keepalive { wal_end: 47 }])
                .collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let config = reader_config();
        let publisher = Publisher {
            ack_through: Some(AtomicU64::new(0)),
            ..Publisher::default()
        };
        let retry = async |_| panic!("all publishes are accepted");
        let mut reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
        let mut context = Context::from_waker(Waker::noop());
        assert!(reader.as_mut().poll(&mut context).is_pending());
        assert!(
            publisher
                .sent
                .lock()
                .unwrap()
                .iter()
                .map(|row| row.sequence)
                .eq(1..=3)
        );
        assert_eq!(confirmed.load(Relaxed), 1);

        let ack_through = publisher.ack_through.as_ref().unwrap();
        ack_through.store(2, Relaxed);
        assert!(reader.as_mut().poll(&mut context).is_pending());
        assert_eq!(confirmed.load(Relaxed), 44);

        ack_through.store(3, Relaxed);
        let Poll::Ready(outcome) = reader.poll(&mut context) else {
            panic!("all acknowledgements are ready");
        };
        outcome.result.unwrap();
        assert_eq!(outcome.commits, 3);
        assert_eq!(confirmed.load(Relaxed), 47);
    }

    #[tokio::test]
    async fn unacknowledged_events_limit_reads_across_transactions() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(MAX_BATCH_EVENTS as u64 + 1)
                .chain([ReplicationFrame::Keepalive {
                    wal_end: 42 + MAX_BATCH_EVENTS as u64 * 2,
                }])
                .collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let config = reader_config();
        let publisher = Publisher {
            ack_through: Some(AtomicU64::new(0)),
            ..Publisher::default()
        };
        let retry = async |_| panic!("all publishes are accepted");
        let mut reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
        let mut context = Context::from_waker(Waker::noop());
        assert!(reader.as_mut().poll(&mut context).is_pending());
        assert_eq!(publisher.sent.lock().unwrap().len(), MAX_BATCH_EVENTS);
        assert_eq!(confirmed.load(Relaxed), 1);

        publisher
            .ack_through
            .as_ref()
            .unwrap()
            .store(u64::MAX, Relaxed);
        let Poll::Ready(outcome) = reader.poll(&mut context) else {
            panic!("confirmation must resume when acknowledgements arrive");
        };
        outcome.result.unwrap();
        assert_eq!(outcome.commits, MAX_BATCH_EVENTS as u64 + 1);
    }

    #[tokio::test]
    async fn a_middle_publish_failure_retries_the_unsettled_rows_in_order() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: [
                begin(41),
                row(),
                row(),
                row(),
                ReplicationFrame::Keepalive { wal_end: 41 },
                commit(41),
                ReplicationFrame::Keepalive { wal_end: 42 },
            ]
            .into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let config = reader_config();
        let publisher = Publisher {
            ack_script: Mutex::new(
                [
                    (2, Err(anyhow::anyhow!("first refusal"))),
                    (3, Err(anyhow::anyhow!(WRONG_LAST))),
                ]
                .into(),
            ),
            ..Publisher::default()
        };
        let retry = async |_| {
            assert_eq!(confirmed.load(Relaxed), 1);
            false
        };
        let reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(outcome) = reader.poll(&mut context) else {
            panic!("the retries must settle");
        };
        outcome.result.unwrap();
        assert!(
            publisher
                .sent
                .lock()
                .unwrap()
                .iter()
                .map(|row| row.sequence)
                .eq([1, 2, 3, 2, 3])
        );
        assert_eq!(
            publisher.info_reads.load(Relaxed),
            2,
            "read the tail again for the first failure"
        );
        assert_eq!(confirmed.load(Relaxed), 42);
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_batch_of_successor_refusals_retries_within_the_duplicate_window() {
        let confirmed = AtomicU64::new(1);
        let count = MAX_BATCH_EVENTS as u64;
        let mut input = Input {
            frames: transactions(count).collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            ack_script: Mutex::new(
                (1..=count)
                    .map(|sequence| (sequence, Err(anyhow::anyhow!(WRONG_LAST))))
                    .collect(),
            ),
            ..Publisher::default()
        };
        let config = reader_config();
        let started = tokio::time::Instant::now();
        let outcome = drain(&mut input, &config, &publisher, &|| false, &async |delay| {
            tokio::time::sleep(delay).await;
            false
        })
        .await;
        outcome.result.unwrap();
        assert!(started.elapsed() < CDC_DUPLICATE_WINDOW);
        assert_eq!(publisher.stream_tail.load(Relaxed), count);
        assert_eq!(confirmed.load(Relaxed), 42 + (count - 1) * 2);
    }

    #[tokio::test]
    async fn a_lost_ack_checks_the_original_sequence_after_the_tail_advances() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(2)
                .chain([ReplicationFrame::Keepalive { wal_end: 44 }])
                .collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let config = reader_config();
        let publisher = Publisher {
            ack_script: Mutex::new(
                [
                    (1, Err(anyhow::anyhow!("ack lost"))),
                    (
                        3,
                        Ok(Published {
                            sequence: 1,
                            duplicate: true,
                        }),
                    ),
                ]
                .into(),
            ),
            ..Publisher::default()
        };
        let retry = async |_| {
            assert_eq!(confirmed.load(Relaxed), 1);
            publisher.stream_tail.store(2, Relaxed);
            false
        };
        let reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(outcome) = reader.poll(&mut context) else {
            panic!("matching duplicate acknowledgement must settle");
        };
        outcome.result.unwrap();
        assert!(
            publisher
                .sent
                .lock()
                .unwrap()
                .iter()
                .map(|row| row.sequence)
                .eq([1, 2, 3])
        );
        assert_eq!(confirmed.load(Relaxed), 44);
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_batch_of_lost_acks_is_probed_in_order_before_expiry() {
        let confirmed = AtomicU64::new(1);
        let count = MAX_BATCH_EVENTS as u64;
        let mut input = Input {
            frames: std::iter::once(begin(41))
                .chain(std::iter::repeat_with(row).take(MAX_BATCH_EVENTS))
                .chain([commit(41)])
                .collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            probe_delay: Some(Duration::from_millis(600)),
            ack_script: Mutex::new(
                (1..=count)
                    .map(|sequence| (sequence, Err(anyhow::anyhow!("ack lost"))))
                    .chain((1..=count).map(|sequence| {
                        (
                            count + 1,
                            Ok(Published {
                                sequence,
                                duplicate: true,
                            }),
                        )
                    }))
                    .collect(),
            ),
            ..Publisher::default()
        };
        let started = tokio::time::Instant::now();
        let outcome = drain(
            &mut input,
            &reader_config(),
            &publisher,
            &|| false,
            &async |delay| {
                publisher.stream_tail.store(count, Relaxed);
                tokio::time::sleep(delay).await;
                false
            },
        )
        .await;
        outcome.result.unwrap();
        assert!(started.elapsed() < CDC_DUPLICATE_WINDOW);
        assert!(
            publisher
                .sent
                .lock()
                .unwrap()
                .iter()
                .map(|row| row.ordinal)
                .eq((0..count).chain(0..count))
        );
        assert_eq!(confirmed.load(Relaxed), 42);
    }

    #[tokio::test(start_paused = true)]
    async fn an_outage_longer_than_the_duplicate_window_recovers_if_nothing_was_stored() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(1)
                .chain([ReplicationFrame::Keepalive { wal_end: 42 }])
                .collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            ack_script: Mutex::new([(1, Err(anyhow::anyhow!("NATS unavailable")))].into()),
            ..Publisher::default()
        };
        let started = tokio::time::Instant::now();
        let outcome = drain(
            &mut input,
            &reader_config(),
            &publisher,
            &|| false,
            &async |delay| {
                assert_eq!(confirmed.load(Relaxed), 1);
                assert_eq!(publisher.stream_tail.load(Relaxed), 0);
                tokio::time::sleep(delay).await;
                if started.elapsed() <= CDC_DUPLICATE_WINDOW {
                    publisher
                        .ack_script
                        .lock()
                        .unwrap()
                        .push_back((1, Err(anyhow::anyhow!("NATS unavailable"))));
                }
                false
            },
        )
        .await;
        outcome.result.unwrap();
        assert!(started.elapsed() > CDC_DUPLICATE_WINDOW);
        assert_eq!(publisher.stream_tail.load(Relaxed), 1);
        assert_eq!(confirmed.load(Relaxed), 42);
    }

    #[tokio::test]
    async fn a_second_reader_with_a_stale_sequence_cannot_rebase_its_failed_message() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(2)
                .chain([ReplicationFrame::Keepalive { wal_end: 44 }])
                .collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let config = reader_config();
        let publisher = Publisher {
            ack_script: Mutex::new(
                [1, 3]
                    .into_iter()
                    .map(|sequence| (sequence, Err(anyhow::anyhow!(WRONG_LAST))))
                    .collect(),
            ),
            ..Publisher::default()
        };
        let retry = async |_| {
            publisher.stream_tail.store(2, Relaxed);
            false
        };
        let reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(outcome) = reader.poll(&mut context) else {
            panic!("a stale reader must stop");
        };
        assert!(outcome.result.unwrap_err().is_publish_order_gap());
        assert!(
            publisher
                .sent
                .lock()
                .unwrap()
                .iter()
                .map(|row| row.sequence)
                .eq([1, 2, 3])
        );
        assert_eq!(confirmed.load(Relaxed), 1);
    }

    #[tokio::test]
    async fn duplicate_in_process_retries_the_same_message_or_stops_at_the_limit() {
        for (conflicts, stops) in [(1, false), (DUPLICATE_IN_PROCESS_RETRIES + 1, true)] {
            let confirmed = AtomicU64::new(1);
            let mut input = Input {
                frames: transactions(1)
                    .chain([ReplicationFrame::Keepalive { wal_end: 42 }])
                    .collect(),
                confirmed: &confirmed,
                hold_open: false,
                late_frame: None,
            };
            let config = reader_config();
            let publisher = Publisher {
                ack_script: Mutex::new(
                    (0..conflicts)
                        .map(|_| (1, Err(anyhow::anyhow!(IN_PROCESS))))
                        .collect(),
                ),
                ..Publisher::default()
            };
            let waits = AtomicUsize::new(0);
            let retry = async |delay: Duration| {
                assert!(!delay.is_zero());
                assert_eq!(confirmed.load(Relaxed), 1);
                waits.fetch_add(1, Relaxed);
                false
            };
            let reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
            let mut context = Context::from_waker(Waker::noop());
            let Poll::Ready(outcome) = reader.poll(&mut context) else {
                panic!("the scripted conflicts must run to completion");
            };
            if stops {
                assert!(outcome.result.unwrap_err().is_publish_order_gap());
                assert_eq!(confirmed.load(Relaxed), 1);
            } else {
                outcome.result.unwrap();
                assert_eq!(confirmed.load(Relaxed), 42);
            }
            assert_eq!(
                waits.load(Relaxed) as u64,
                conflicts.min(DUPLICATE_IN_PROCESS_RETRIES)
            );
            assert!(
                publisher
                    .sent
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|row| row.sequence == 1)
            );
        }
    }

    #[tokio::test]
    async fn a_wrong_ack_sequence_stops_with_a_capture_gap_even_for_a_nonduplicate() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(3)
                .chain([ReplicationFrame::Keepalive { wal_end: 46 }])
                .collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let config = reader_config();
        let publisher = Publisher {
            ack_script: Mutex::new(
                [(
                    2,
                    Ok(Published {
                        sequence: 3,
                        duplicate: false,
                    }),
                )]
                .into(),
            ),
            ..Publisher::default()
        };
        let retry = async |_| panic!("a sequence mismatch must stop without retry");
        let reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(outcome) = reader.poll(&mut context) else {
            panic!("the reader must stop immediately");
        };
        let failure = outcome.result.unwrap_err();
        assert_eq!(failure.fate, SessionFate::CaptureGap);
        assert!(failure.is_publish_order_gap());
        assert_eq!(confirmed.load(Relaxed), 42);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_waits_for_the_open_commit_and_its_ack() {
        let confirmed = AtomicU64::new(1);
        let (send_commit, mut commit_frame) = tokio::sync::oneshot::channel();
        let mut input = Input {
            frames: [begin(41), row()].into(),
            confirmed: &confirmed,
            hold_open: true,
            late_frame: Some(LateFrame {
                receiver: &mut commit_frame,
                server_confirmed: None,
            }),
        };
        let publisher = Publisher {
            ack_through: Some(AtomicU64::new(0)),
            ..Publisher::default()
        };
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let config = reader_config();
        let mut reader = pin!(super::drain(
            &mut input,
            &config,
            &publisher,
            &|| false,
            &async |_| false,
            async { stopped.await.unwrap() },
        ));
        let mut context = Context::from_waker(Waker::noop());
        assert!(reader.as_mut().poll(&mut context).is_pending());
        assert_eq!(publisher.sent.lock().unwrap().len(), 1);
        stop.send(()).unwrap();
        assert!(reader.as_mut().poll(&mut context).is_pending());

        tokio::time::advance(Duration::from_secs(1)).await;
        send_commit.send(commit(41)).unwrap();
        assert!(reader.as_mut().poll(&mut context).is_pending());
        assert_eq!(confirmed.load(Relaxed), 1);
        publisher.ack_through.as_ref().unwrap().store(1, Relaxed);
        let Poll::Ready(outcome) = reader.poll(&mut context) else {
            panic!("shutdown must finish the delayed commit");
        };
        outcome.result.unwrap();
        assert_eq!(confirmed.load(Relaxed), 42);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_holds_the_position_if_the_ack_never_arrives() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(1).collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            ack_through: Some(AtomicU64::new(0)),
            ..Publisher::default()
        };
        let outcome = tokio::time::timeout(
            SHUTDOWN_ACK_WAIT + Duration::from_secs(1),
            drain(
                &mut input,
                &reader_config(),
                &publisher,
                &|| false,
                &async |_| false,
            ),
        )
        .await
        .unwrap();
        outcome.result.unwrap();
        assert_eq!(confirmed.load(Relaxed), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_detects_a_late_wrong_ack_after_a_retryable_failure() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(2).collect(),
            confirmed: &confirmed,
            hold_open: true,
            late_frame: None,
        };
        let publisher = Publisher {
            ack_through: Some(AtomicU64::new(0)),
            delayed_ack: Some((2, Duration::from_millis(1))),
            ack_script: Mutex::new(
                [
                    (1, Err(anyhow::anyhow!("lost acknowledgement"))),
                    (
                        2,
                        Ok(Published {
                            sequence: 1,
                            duplicate: false,
                        }),
                    ),
                ]
                .into(),
            ),
            ..Publisher::default()
        };
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let config = reader_config();
        let mut reader = pin!(super::drain(
            &mut input,
            &config,
            &publisher,
            &|| false,
            &async |_| panic!("shutdown must not retry"),
            async { stopped.await.unwrap() },
        ));
        let mut context = Context::from_waker(Waker::noop());
        assert!(reader.as_mut().poll(&mut context).is_pending());
        stop.send(()).unwrap();
        publisher.ack_through.as_ref().unwrap().store(2, Relaxed);
        assert!(reader.as_mut().poll(&mut context).is_pending());

        let outcome = tokio::time::timeout(Duration::from_secs(1), reader)
            .await
            .expect("the wrong acknowledgement arrives before shutdown expires");
        assert!(outcome.result.unwrap_err().is_publish_order_gap());
        assert_eq!(confirmed.load(Relaxed), 1);
        assert_eq!(publisher.sent.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_failed_publish_does_not_hide_a_later_wrong_ack() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(3).collect(),
            confirmed: &confirmed,
            hold_open: true,
            late_frame: None,
        };
        let publisher = Publisher {
            ack_script: Mutex::new(
                [
                    (1, Err(anyhow::anyhow!(WRONG_LAST))),
                    (
                        2,
                        Ok(Published {
                            sequence: 1,
                            duplicate: false,
                        }),
                    ),
                    (3, Err(anyhow::anyhow!(IN_PROCESS))),
                ]
                .into(),
            ),
            ..Publisher::default()
        };
        let outcome = drain(
            &mut input,
            &reader_config(),
            &publisher,
            &|| false,
            &async |_| panic!("a queued wrong ack must stop the reader before any retry"),
        )
        .await;
        assert!(outcome.result.unwrap_err().is_publish_order_gap());
        assert_eq!(confirmed.load(Relaxed), 1);
        assert_eq!(outcome.duplicate_in_process, 1);
    }

    #[tokio::test]
    async fn a_replayed_begin_does_not_publish_the_open_transaction_again() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: [begin(41), row(), begin(41), row(), commit(41)].into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher::default();
        let outcome = drain(
            &mut input,
            &reader_config(),
            &publisher,
            &|| false,
            &async |_| panic!("a repeated Begin must not retry a publish"),
        )
        .await;
        assert_eq!(outcome.result.unwrap_err().fate, SessionFate::Reopen);
        assert_eq!(publisher.sent.lock().unwrap().len(), 1);
        assert_eq!(confirmed.load(Relaxed), 1);
    }

    #[tokio::test]
    async fn mismatched_commit_reopens_without_confirmation() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: [
                begin(40),
                ReplicationFrame::Commit {
                    commit_lsn: 41,
                    end_lsn: 42,
                },
            ]
            .into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let config = reader_config();
        let publisher = Publisher::default();
        let retry = async |_| panic!("a mismatched commit cannot be retried");
        let mut reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(outcome) = reader.as_mut().poll(&mut context) else {
            panic!("a mismatched commit must end the session");
        };
        assert_eq!(outcome.result.unwrap_err().fate, SessionFate::Reopen);
        assert_eq!(confirmed.load(Relaxed), 1);
    }

    #[tokio::test]
    async fn late_causation_does_not_stamp_later_rows() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: [
                begin(41),
                row(),
                ReplicationFrame::Message {
                    flags: 1,
                    prefix: "wamn.causation".into(),
                    content: Bytes::from_static(br#"{"run":"parent","root":"root","depth":3}"#),
                },
                row(),
                ReplicationFrame::Commit {
                    commit_lsn: 41,
                    end_lsn: 42,
                },
            ]
            .into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let config = reader_config();
        let publisher = Publisher::default();
        let retry = async |_| panic!("publishing must succeed");
        let mut reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(outcome) = reader.as_mut().poll(&mut context) else {
            panic!("the reader must finish");
        };
        outcome.result.unwrap();
        let sent = publisher.sent.lock().unwrap();
        let later_row = sent.iter().find(|row| row.ordinal == 1).unwrap();
        assert!(later_row.causation.is_none());
    }

    fn prepare_test_message(envelope: Envelope, replica_key: &[Arc<str>]) -> PreparedEvent {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: VecDeque::new(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let event = SourceEvent::Cdc(envelope);
        let mut message = PreparedEvent::new(&event, "subject".into(), "id".into()).unwrap();
        if message.payload.len() > PAYLOAD_LIMIT {
            let mut prepared = pin!(trim_message(
                &mut input,
                1,
                event,
                &mut message,
                PAYLOAD_LIMIT,
                replica_key,
            ));
            let mut context = Context::from_waker(Waker::noop());
            let Poll::Ready(result) = prepared.as_mut().poll(&mut context) else {
                panic!("preparing an event with a ready source must settle");
            };
            result.unwrap();
        }
        message
    }

    #[test]
    fn oversized_event_trims_old_then_new_by_encoded_value_size() {
        let envelope = serde_json::from_value(serde_json::json!({
            "op": "update",
            "old": {
                "id": "k".repeat(560_000), "replica_key": "r".repeat(50_000),
                "serial": "12", "project_id": "acme--dev--orders",
                "escaped": "\"".repeat(270_000), "plain": "p".repeat(330_000)
            },
            "new": {"id": "7", "big": "b".repeat(800_000), "keep": "k".repeat(100_000), "note": null},
            "unavailable": [{"image": "new", "column": "toasted"}],
            "package_id": "orders", "entity": "order", "table": "orders",
            "identity": {"system_id": 1, "timeline": 1, "commit_lsn": 41, "row_ordinal": 0},
            "txid": 1, "commit_ts": "2026-07-18T12:00:00Z"
        }))
        .unwrap();
        let msg = prepare_test_message(envelope, &["replica_key".into()]);
        assert!(msg.payload.len() <= PAYLOAD_LIMIT);
        let SourceEvent::Cdc(event) = SourceEvent::decode(&msg.payload).unwrap();
        assert_eq!(
            event
                .unavailable
                .iter()
                .map(|column| (column.image, column.column.as_str()))
                .collect::<Vec<_>>(),
            [
                (Image::New, "toasted"),
                (Image::Old, "escaped"),
                (Image::Old, "plain"),
                (Image::New, "big")
            ],
        );
        let old = event.old.as_ref().unwrap();
        assert_eq!(old["id"].as_str().unwrap().len(), 560_000);
        assert_eq!(old["replica_key"].as_str().unwrap().len(), 50_000);
        assert_eq!(old["serial"], "12");
        assert_eq!(old["project_id"], "acme--dev--orders");
        assert!(!old.contains_key("escaped") && !old.contains_key("plain"));
        let new = event.new.as_ref().unwrap();
        assert!(!new.contains_key("big") && !new.contains_key("toasted"));
        assert!(new["note"].is_null());
        let input = crate::matching::event_input(&event);
        assert_eq!(
            input["unavailable"],
            serde_json::json!([
                {"image": "new", "column": "toasted"}, {"image": "old", "column": "escaped"},
                {"image": "old", "column": "plain"}, {"image": "new", "column": "big"}
            ])
        );
    }

    #[test]
    fn size_check_includes_unavailable_entries_and_preserves_an_absent_image() {
        let envelope: Envelope = serde_json::from_value(serde_json::json!({
            "op": "update", "new": {"id": "7", "body": ""},
            "unavailable": [{"image": "new", "column": "toasted"}],
            "package_id": "orders", "entity": "order", "table": "orders",
            "identity": {"system_id": 1, "timeline": 1, "commit_lsn": 41, "row_ordinal": 0},
            "txid": 1, "commit_ts": "2026-07-18T12:00:00Z"
        }))
        .unwrap();
        let event = SourceEvent::Cdc(envelope);
        let fixed_size = serde_json::to_vec(&event).unwrap().len();
        let SourceEvent::Cdc(mut envelope) = event;
        envelope.new.as_mut().unwrap()["body"] = "b".repeat(PAYLOAD_LIMIT - fixed_size + 1).into();
        let msg = prepare_test_message(envelope, &[]);
        let SourceEvent::Cdc(event) = SourceEvent::decode(&msg.payload).unwrap();
        assert!(event.old.is_none());
        let new = event.new.unwrap();
        assert_eq!(new["id"], "7");
        assert!(!new.contains_key("body"));
        assert!(event.unavailable.contains(&UnavailableColumn {
            image: Image::New,
            column: "body".into()
        }));
    }

    #[tokio::test]
    async fn a_protected_row_that_fits_only_without_a_predecessor_is_published() {
        let confirmed = AtomicU64::new(1);
        let large_key = ReplicationFrame::Row {
            op: Op::Insert,
            schema: "orders".into(),
            table: "orders".into(),
            relation_oid: 1,
            old: None,
            new: Some(
                [("id".into(), "k".repeat(2_048).into())]
                    .into_iter()
                    .collect(),
            ),
            replica_key: ["id".into()].into(),
            unavailable: Vec::new(),
        };
        let mut input = Input {
            frames: [begin(41), row(), large_key, commit(41)].into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            pipelined_payload_limit: Some(1_024),
            ..Publisher::default()
        };
        let outcome = drain(
            &mut input,
            &reader_config(),
            &publisher,
            &|| false,
            &async |_| panic!("a payload that fits without the predecessor does not need a retry"),
        )
        .await;
        outcome.result.unwrap();
        assert_eq!(publisher.stream_tail.load(Relaxed), 2);
        assert_eq!(confirmed.load(Relaxed), 42);
    }

    #[tokio::test]
    async fn a_large_key_or_a_broker_size_refusal_stops_without_retry_or_confirmation() {
        for (size, refuse_payload) in [(PAYLOAD_LIMIT, false), (1, true)] {
            let confirmed = AtomicU64::new(1);
            let mut input = Input {
                frames: [
                    ReplicationFrame::Begin {
                        txid: 1,
                        commit_ts: chrono::DateTime::UNIX_EPOCH,
                        commit_lsn: 41,
                    },
                    ReplicationFrame::Row {
                        op: Op::Insert,
                        schema: "orders".into(),
                        table: "orders".into(),
                        relation_oid: 1,
                        old: None,
                        new: Some(
                            [("id".into(), "k".repeat(size).into())]
                                .into_iter()
                                .collect(),
                        ),
                        replica_key: Arc::default(),
                        unavailable: Vec::new(),
                    },
                    ReplicationFrame::Commit {
                        commit_lsn: 41,
                        end_lsn: 42,
                    },
                ]
                .into(),
                confirmed: &confirmed,
                hold_open: false,
                late_frame: None,
            };
            let config = reader_config();
            let publisher = Publisher {
                refuse_payload,
                ..Publisher::default()
            };
            let retry = async |_| panic!("a payload refusal cannot be retried");
            let mut reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
            let mut context = Context::from_waker(Waker::noop());
            let Poll::Ready(outcome) = reader.as_mut().poll(&mut context) else {
                panic!("a payload refusal must stop the reader");
            };
            assert_eq!(outcome.result.unwrap_err().fate, SessionFate::Fatal);
            assert_eq!(confirmed.load(Relaxed), 1);
            let sent = publisher.sent.lock().unwrap();
            if refuse_payload {
                assert!(sent.iter().map(|row| row.ordinal).eq([0]));
            } else {
                assert!(sent.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn an_input_error_waits_for_a_wrong_ack_without_confirming() {
        let confirmed = AtomicU64::new(1);
        let (send_frame, mut receive_frame) = tokio::sync::oneshot::channel();
        drop(send_frame);
        let mut input = Input {
            frames: [begin(41), row(), commit(41)].into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: Some(LateFrame {
                receiver: &mut receive_frame,
                server_confirmed: None,
            }),
        };
        let publisher = Publisher {
            delayed_ack: Some((1, Duration::from_millis(1))),
            ack_script: Mutex::new(
                [(
                    1,
                    Ok(Published {
                        sequence: 2,
                        duplicate: false,
                    }),
                )]
                .into(),
            ),
            ..Publisher::default()
        };
        tokio::time::pause();
        let outcome = drain(
            &mut input,
            &reader_config(),
            &publisher,
            &|| false,
            &async |_| panic!("the reader cannot retry once input fails"),
        )
        .await;
        assert!(outcome.result.unwrap_err().is_publish_order_gap());
        assert_eq!(confirmed.load(Relaxed), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_relation_during_replay_holds_the_position() {
        let confirmed = AtomicU64::new(40);
        let mut unmapped = row();
        let ReplicationFrame::Row { relation_oid, .. } = &mut unmapped else {
            unreachable!()
        };
        *relation_oid = UNMAPPED_RELATION;
        let mut input = Input {
            frames: [begin(41), unmapped, commit(41)].into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher::default();
        let verified = std::sync::atomic::AtomicBool::new(false);
        let outcome = drain_checked(
            &mut input,
            &reader_config(),
            &publisher,
            &|| false,
            &async |_| panic!("the reader cannot publish before it verifies replay"),
            std::future::pending(),
            ReplayCheck {
                writer_sequence: 2,
                prefix: ReplayPrefix {
                    events: [ReplayEvent {
                        identity: CdcIdentity {
                            system_id: 1,
                            timeline: 1,
                            commit_lsn: 41,
                            row_ordinal: 0,
                        },
                        subject: "evt.acme.dev.orders.order.insert".into(),
                    }]
                    .into(),
                },
                deadline: tokio::time::Instant::now() + Duration::from_secs(1),
                verified: &verified,
            },
        )
        .await;
        assert_eq!(outcome.result.unwrap_err().fate, SessionFate::CaptureGap);
        assert_eq!(confirmed.load(Relaxed), 40);
        assert!(!verified.load(Relaxed));
        assert!(publisher.batches.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_relation_lookup_failure_does_not_hide_a_late_wrong_ack() {
        let confirmed = AtomicU64::new(1);
        let mut unavailable = row();
        let ReplicationFrame::Row { relation_oid, .. } = &mut unavailable else {
            unreachable!()
        };
        *relation_oid = UNAVAILABLE_RELATION;
        let mut input = Input {
            frames: [begin(41), row(), unavailable, commit(41)].into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            reply_delay: Some(Duration::from_millis(1)),
            ack_script: Mutex::new(
                [(
                    1,
                    Ok(Published {
                        sequence: 2,
                        duplicate: false,
                    }),
                )]
                .into(),
            ),
            ..Publisher::default()
        };
        let outcome = drain(
            &mut input,
            &reader_config(),
            &publisher,
            &|| false,
            &async |_| panic!("the reader cannot retry after the lookup fails"),
        )
        .await;
        assert!(outcome.result.unwrap_err().is_publish_order_gap());
        assert_eq!(confirmed.load(Relaxed), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn restart_pipelines_delayed_probes_across_unconfirmed_transactions() {
        let confirmed = AtomicU64::new(1);
        let replay_count = MAX_BATCH_EVENTS + 17;
        let tail = replay_count as u64;
        let mut input = Input {
            frames: transactions(tail + 1).collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            reply_delay: Some(Duration::from_secs(1)),
            stream_tail: AtomicU64::new(tail),
            ack_script: Mutex::new(
                (1..=tail)
                    .map(|sequence| {
                        (
                            tail + 1,
                            Ok(Published {
                                sequence,
                                duplicate: true,
                            }),
                        )
                    })
                    .collect(),
            ),
            ..Publisher::default()
        };
        let started = tokio::time::Instant::now();
        let config = reader_config();
        let retry = async |_| panic!("all IDs in the replayed prefix are still available");
        let check_in_flight = async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            assert_eq!(publisher.sent.lock().unwrap().len(), MAX_BATCH_EVENTS + 1);
            assert_eq!(confirmed.load(Relaxed), 42);
        };
        let (outcome, ()) = tokio::join!(
            drain(&mut input, &config, &publisher, &|| false, &retry,),
            check_in_flight
        );
        outcome.result.unwrap();
        assert!(started.elapsed() < CDC_DUPLICATE_WINDOW);
        assert_eq!(confirmed.load(Relaxed), 42 + tail * 2);
        assert_eq!(publisher.stream_tail.load(Relaxed), tail + 1);
        let sent = publisher.sent.lock().unwrap();
        assert!(sent[0].payload_len > 0);
        assert!(sent[1..replay_count].iter().all(|msg| msg.payload_len == 0));
        assert!(sent[replay_count].payload_len > 0);
    }

    #[tokio::test]
    async fn restart_holds_confirmation_if_a_known_replay_id_is_missing() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(4).collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            stream_tail: AtomicU64::new(3),
            ack_script: Mutex::new(
                [
                    (
                        4,
                        Ok(Published {
                            sequence: 1,
                            duplicate: true,
                        }),
                    ),
                    (4, Err(anyhow::anyhow!(WRONG_LAST))),
                    (
                        4,
                        Ok(Published {
                            sequence: 3,
                            duplicate: true,
                        }),
                    ),
                ]
                .into(),
            ),
            ..Publisher::default()
        };
        let outcome = drain(
            &mut input,
            &reader_config(),
            &publisher,
            &|| false,
            &async |_| panic!("the broker reported that the required ID is missing"),
        )
        .await;
        assert!(outcome.result.unwrap_err().is_publish_order_gap());
        assert_eq!(confirmed.load(Relaxed), 42);
        assert_eq!(publisher.stream_tail.load(Relaxed), 3);
    }

    #[tokio::test]
    async fn restart_probes_before_refusing_an_oversized_protected_event() {
        let protected_row = || ReplicationFrame::Row {
            op: Op::Insert,
            schema: "orders".into(),
            table: "orders".into(),
            relation_oid: 1,
            old: None,
            new: Some([("id".into(), "key".into())].into_iter().collect()),
            replica_key: ["id".into()].into(),
            unavailable: Vec::new(),
        };
        let confirmed = AtomicU64::new(1);
        let run_input = || Input {
            frames: [begin(41), protected_row(), commit(41)].into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let config = reader_config();
        let original = Publisher {
            stream_tail: AtomicU64::new(9),
            ..Publisher::default()
        };
        let retry = async |_| panic!("the broker replies without a retry");
        drain(&mut run_input(), &config, &original, &|| false, &retry)
            .await
            .result
            .unwrap();
        let limit = original.sent.lock().unwrap()[0].payload_len;
        let tail = original.stream_tail.load(Relaxed);
        assert_eq!(tail, 10);

        for reply in [
            Ok(Published {
                sequence: tail,
                duplicate: true,
            }),
            Err(anyhow::anyhow!(WRONG_LAST)),
        ] {
            let duplicate = reply.is_ok();
            confirmed.store(1, Relaxed);
            let replay = Publisher {
                single_digit_payload_limit: Some(limit),
                stream_tail: AtomicU64::new(tail),
                ack_script: Mutex::new([(tail + 1, reply)].into()),
                ..Publisher::default()
            };
            let outcome = drain(&mut run_input(), &config, &replay, &|| false, &retry).await;
            if duplicate {
                outcome.result.unwrap();
                assert_eq!(confirmed.load(Relaxed), 42);
            } else {
                assert_eq!(outcome.result.unwrap_err().fate, SessionFate::Fatal);
                assert_eq!(confirmed.load(Relaxed), 1);
            }
            assert_eq!(replay.stream_tail.load(Relaxed), tail);
            let sent = replay.sent.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].payload_len, 0);
        }
    }

    #[tokio::test]
    async fn restart_publishes_a_trimmed_event_without_sending_a_probe() {
        let confirmed = AtomicU64::new(1);
        let mut large_row = row();
        let ReplicationFrame::Row { new: Some(new), .. } = &mut large_row else {
            unreachable!()
        };
        new.insert("body".into(), "x".repeat(2_048).into());
        let mut input = Input {
            frames: [begin(41), large_row, commit(41)].into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            stream_tail: AtomicU64::new(10),
            single_digit_payload_limit: Some(1_024),
            ..Publisher::default()
        };
        drain(
            &mut input,
            &reader_config(),
            &publisher,
            &|| false,
            &async |_| panic!("the trimmed event needs no retry"),
        )
        .await
        .result
        .unwrap();
        let sent = publisher.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].payload_len > 0);
        assert_eq!(confirmed.load(Relaxed), 42);
    }

    #[test]
    fn parse_causation_accepts_only_the_transactional_wamn_contract() {
        let good = br#"{"run":"f1:evt:9","root":"f1:evt:1","depth":3}"#;
        assert_eq!(
            parse_causation(1, "wamn.causation", good),
            Some(Causation {
                run: "f1:evt:9".into(),
                root: "f1:evt:1".into(),
                depth: 3,
            }),
            "a transactional wamn.causation frame with valid JSON is the stamp"
        );
        // Non-transactional: ignored — the unforgeable property rides on the
        // commit, so only a transactional message counts.
        assert_eq!(parse_causation(0, "wamn.causation", good), None);
        // A foreign prefix is not ours.
        assert_eq!(parse_causation(1, "some.other.prefix", good), None);
        // Malformed / incomplete / smuggling extra fields (deny_unknown_fields):
        // dropped, never a crash.
        assert_eq!(parse_causation(1, "wamn.causation", b"not json"), None);
        assert_eq!(
            parse_causation(1, "wamn.causation", br#"{"run":"a"}"#),
            None
        );
        assert_eq!(
            parse_causation(
                1,
                "wamn.causation",
                br#"{"run":"a","root":"b","depth":1,"x":2}"#
            ),
            None
        );
    }
}
