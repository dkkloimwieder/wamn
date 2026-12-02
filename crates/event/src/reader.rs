//! Read committed row changes into the environment event stream.
//! A transaction advances only after every broker acknowledgement settles.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, hash_map::Entry};
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use wamn_package::{PackageName, manifest::CONTROL_OWNED_RELATION_TABLES};
use wamn_registry::Triple;

use crate::{
    Causation, CdcIdentity, Envelope, Image, Op, SourceEvent, UnavailableColumn, msg_id, subject,
};

/// The changes captured by every CDC publication.
pub const CDC_PUBLISH: &str = "insert, update, delete";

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

/// Send events and settle their broker acknowledgements separately.
pub trait EventPublisher {
    type Ack: Send;

    /// Maximum encoded body size after allowing for this message's headers.
    fn payload_limit(&self, id: &str) -> usize;

    /// Whether the broker refused the size of this message.
    fn is_payload_error(&self, error: &anyhow::Error) -> bool;

    /// Submit one message without waiting for its server acknowledgement.
    fn send(
        &self,
        subject: &str,
        id: &str,
        payload: &Bytes,
    ) -> impl Future<Output = anyhow::Result<Self::Ack>> + Send;

    /// Settle one acknowledgement. True means the message was a duplicate.
    fn settle(&self, ack: Self::Ack) -> impl Future<Output = anyhow::Result<bool>> + Send;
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

/// Metadata and the current publish batch for one committed transaction.
///
/// PostgreSQL sends the commit position in `Begin` and the plugin emits
/// causation before any captured row. The reader confirms progress at
/// `Commit`, after the broker settles every batch.
struct Txn<Ack> {
    txid: u32,
    commit_ts: chrono::DateTime<chrono::Utc>,
    commit_lsn: u64,
    system_id: u64,
    timeline: u32,
    causation: Option<Causation>,
    publish: PublishState<Ack>,
    next_ordinal: u64,
    excluded_by_relation: BTreeMap<String, u64>,
}

/// Totals that the reader logs at the end of a replication session.
#[derive(Default)]
struct DrainSummary {
    commits: u64,
    published: u64,
    deduped: u64,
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
    pub result: Result<(), SessionFailure>,
}

/// Drain a session, settling every acknowledgement before confirming a commit.
/// The caller supplies the stop check and the interruptible retry timer.
pub async fn drain(
    input: &mut impl ReplicationInput,
    args: &ReaderConfig,
    publisher: &impl EventPublisher,
    is_stopping: &impl Fn() -> bool,
    wait_to_retry: &impl AsyncFn(Duration) -> bool,
) -> DrainOutcome {
    let mut summary = DrainSummary::default();
    let result = drain_frames(
        input,
        args,
        publisher,
        is_stopping,
        wait_to_retry,
        &mut summary,
    )
    .await;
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
        result,
    }
}

async fn drain_frames<I: ReplicationInput>(
    input: &mut I,
    args: &ReaderConfig,
    publisher: &impl EventPublisher,
    is_stopping: &impl Fn() -> bool,
    wait_to_retry: &impl AsyncFn(Duration) -> bool,
    summary: &mut DrainSummary,
) -> Result<(), SessionFailure> {
    let mut txn = None;
    // OIDs survive renames, so a resolution stays correct for this session.
    let mut relation_classifications: HashMap<u32, RelationClassification> = HashMap::new();
    while let Some(frame) = input.next_frame().await? {
        let (op, old, new, schema, table, relation_oid, replica_key, unavailable) = match frame {
            ReplicationFrame::Begin {
                txid,
                commit_ts,
                commit_lsn,
            } => {
                let (system_id, timeline) = input.origin(commit_lsn);
                txn = Some(Txn {
                    txid,
                    commit_ts,
                    commit_lsn,
                    system_id,
                    timeline,
                    causation: None,
                    publish: PublishState {
                        messages: Vec::new(),
                        acks: Vec::new(),
                        tally: PublishTally::default(),
                        first_failure: None,
                        retries: 0,
                        retry_delay: Duration::from_millis(500),
                        batch_stalled: false,
                        settled_stall_time: None,
                    },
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
                if commit_transaction(
                    input,
                    args,
                    publisher,
                    transaction,
                    end_lsn,
                    (is_stopping, wait_to_retry),
                    summary,
                )
                .await?
                .is_break()
                {
                    return Ok(());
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
            // With no transaction open, all earlier changes are acknowledged.
            ReplicationFrame::Keepalive { wal_end } => {
                if txn.is_none() && wal_end > input.confirmed_position() {
                    input.confirm(wal_end);
                }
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
        )
        .await?;
        match classification {
            RelationClassification::Entity {
                package_id,
                entity_id,
            } => {
                let envelope = Envelope {
                    op,
                    old: old.map(|row| I::decode_row(&row)).transpose()?,
                    new: new.map(|row| I::decode_row(&row)).transpose()?,
                    unavailable,
                    package_id: package_id.clone(),
                    entity: entity_id.clone(),
                    table: table.to_string(),
                    identity: CdcIdentity {
                        system_id: frame.system_id,
                        timeline: frame.timeline,
                        commit_lsn: frame.commit_lsn,
                        row_ordinal: ordinal,
                    },
                    txid: frame.txid,
                    commit_ts: frame.commit_ts,
                    causation: frame.causation.clone(),
                };
                let subject = subject(
                    &args.target.org,
                    &args.target.project,
                    &args.target.env,
                    &envelope.entity,
                    op,
                );
                let id = msg_id(&args.target.project, &args.target.env, &envelope.identity);
                let limit = publisher.payload_limit(&id);
                let message = prepare_message(
                    input,
                    relation_oid,
                    envelope,
                    subject,
                    id,
                    limit,
                    &replica_key,
                )
                .await?;
                if publish_rows(
                    publisher,
                    is_stopping,
                    wait_to_retry,
                    &mut frame.publish,
                    Some(message),
                    args.stall_threshold,
                )
                .await?
                .is_break()
                {
                    return Ok(());
                }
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
    Ok(())
}

async fn commit_transaction<P: EventPublisher>(
    input: &mut impl ReplicationInput,
    args: &ReaderConfig,
    publisher: &P,
    mut txn: Txn<P::Ack>,
    end_lsn: u64,
    (is_stopping, wait_to_retry): (&impl Fn() -> bool, &impl AsyncFn(Duration) -> bool),
    summary: &mut DrainSummary,
) -> Result<ControlFlow<()>, SessionFailure> {
    if publish_rows(
        publisher,
        is_stopping,
        wait_to_retry,
        &mut txn.publish,
        None,
        args.stall_threshold,
    )
    .await?
    .is_break()
    {
        return Ok(ControlFlow::Break(()));
    }
    summary.published += txn.publish.tally.published;
    summary.deduped += txn.publish.tally.deduped;
    let has_exclusions = !txn.excluded_by_relation.is_empty();
    merge_relation_counts(&mut summary.excluded_by_relation, txn.excluded_by_relation);
    input.confirm(end_lsn);
    summary.commits += 1;
    if let Some(stall_time) = txn.publish.settled_stall_time {
        tracing::info!(
            target: "wamn::event_reader",
            event = "CDC_PUBLISH_RECOVERED",
            publish_retries = txn.publish.retries,
            publish_stall_seconds = stall_time.as_secs(),
            "JetStream publish recovered"
        );
    }
    if has_exclusions {
        tracing::info!(
            target: "wamn::event_reader",
            excluded_by_relation = ?summary.excluded_by_relation,
            "CDC exclusions committed"
        );
    }
    Ok(ControlFlow::Continue(()))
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
            let resolved = input.relation_classification(schema, relation_oid).await?;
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

/// Maximum number of encoded events in one batch awaiting acknowledgement.
const MAX_IN_FLIGHT: usize = 256;

/// One row event's wire form, prepared once and re-published as-is on a retry
/// (the `Nats-Msg-Id` in `id` is what the JetStream duplicate window keys on).
struct PreparedMsg {
    subject: String,
    id: String,
    payload: Bytes,
}

async fn prepare_message(
    input: &mut impl ReplicationInput,
    relation_oid: u32,
    envelope: Envelope,
    subject: String,
    id: String,
    limit: usize,
    replica_key: &[Arc<str>],
) -> Result<PreparedMsg, SessionFailure> {
    let mut event = SourceEvent::Cdc(envelope);
    let mut payload = Vec::new();
    encode(&mut payload, &event)?;
    if payload.len() <= limit {
        return Ok(PreparedMsg {
            subject,
            id,
            payload: payload.into(),
        });
    }

    let original_size = payload.len();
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
            encode(&mut payload, value)?;
            candidates.push((Reverse(payload.len()), column.clone(), image));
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
        encode(&mut payload, &event)?;
        if payload.len() <= limit {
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
            payload.shrink_to_fit();
            return Ok(PreparedMsg {
                subject,
                id,
                payload: payload.into(),
            });
        }
    }

    let SourceEvent::Cdc(envelope) = &event;
    Err(SessionFailure {
        fate: SessionFate::Fatal,
        source: anyhow::anyhow!(
            "CDC event {id} on {subject} for table {} needs {} bytes with only protected columns and envelope metadata. The body limit is {limit} bytes.",
            envelope.table,
            payload.len()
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

/// Pending events and stall tracking for one transaction.
struct PublishState<Ack> {
    messages: Vec<PreparedMsg>,
    acks: Vec<Ack>,
    tally: PublishTally,
    first_failure: Option<Instant>,
    retries: u64,
    retry_delay: Duration,
    batch_stalled: bool,
    settled_stall_time: Option<Duration>,
}

/// Counts folded into the session summary after the transaction settles.
#[derive(Default)]
struct PublishTally {
    published: u64,
    deduped: u64,
}

/// Publish retry states based on the configured stall threshold.
#[derive(Debug, PartialEq, Eq)]
enum StallLevel {
    /// Log a retry warning below the threshold.
    Retrying,
    /// Emit `CDC_PUBLISH_STALLED` at or above the threshold.
    Stalled,
}

/// Classify a retry by the time since publishing first failed for this batch.
fn stall_level(stall: Duration, threshold: Duration) -> StallLevel {
    if stall >= threshold {
        StallLevel::Stalled
    } else {
        StallLevel::Retrying
    }
}

/// Send each row as it arrives. Settle acknowledgements at the limit or commit.
async fn publish_rows<P: EventPublisher>(
    publisher: &P,
    is_stopping: &impl Fn() -> bool,
    wait_to_retry: &impl AsyncFn(Duration) -> bool,
    state: &mut PublishState<P::Ack>,
    message: Option<PreparedMsg>,
    stall_threshold: Duration,
) -> Result<ControlFlow<()>, SessionFailure> {
    let settle = if let Some(message) = message {
        state.messages.push(message);
        state.messages.len() == MAX_IN_FLIGHT
    } else {
        true
    };
    if is_stopping() {
        return Ok(ControlFlow::Break(()));
    }
    if state.messages.is_empty() {
        return Ok(ControlFlow::Continue(()));
    }
    let mut first_unacked = 0;
    loop {
        match publish_pass(publisher, is_stopping, state, &mut first_unacked, settle).await {
            PassOutcome::Complete => return Ok(ControlFlow::Continue(())),
            PassOutcome::Cancelled => return Ok(ControlFlow::Break(())),
            PassOutcome::Failed { index, source: e } => {
                state.acks.clear();
                if publisher.is_payload_error(&e) {
                    let msg = &state.messages[index];
                    return Err(SessionFailure {
                        fate: SessionFate::Fatal,
                        source: e.context(format!(
                            "broker refused CDC event {} on {} due to its size",
                            msg.id, msg.subject
                        )),
                    });
                }
                state.retries += 1;
                let first_failure = state.first_failure.get_or_insert_with(Instant::now);
                let stall = first_failure.elapsed();
                let subject = state.messages[first_unacked].subject.as_str();
                let id = state.messages[first_unacked].id.as_str();
                match stall_level(stall, stall_threshold) {
                    StallLevel::Retrying => tracing::warn!(
                        target: "wamn::event_reader",
                        subject,
                        id,
                        publish_retries = state.retries,
                        publish_stall_seconds = stall.as_secs(),
                        error = %format_args!("{e:#}"),
                        "publish unacked — holding the LSN; retrying from the first unacked row"
                    ),
                    StallLevel::Stalled => {
                        state.batch_stalled = true;
                        tracing::error!(
                            target: "wamn::event_reader",
                            event = "CDC_PUBLISH_STALLED",
                            subject,
                            id,
                            publish_retries = state.retries,
                            publish_stall_seconds = stall.as_secs(),
                            error = %format_args!("{e:#}"),
                            "JetStream publish stalled. The reader holds the replication position and PostgreSQL retains WAL. \
                             Restore JetStream publishing and preserve the slot."
                        );
                    }
                }
                if wait_to_retry(state.retry_delay).await || is_stopping() {
                    return Ok(ControlFlow::Break(()));
                }
                state.retry_delay = (state.retry_delay * 2).min(Duration::from_secs(10));
            }
        }
    }
}

enum PassOutcome {
    Complete,
    Cancelled,
    Failed { index: usize, source: anyhow::Error },
}

async fn publish_pass<P: EventPublisher>(
    publisher: &P,
    is_stopping: &impl Fn() -> bool,
    state: &mut PublishState<P::Ack>,
    first_unacked: &mut usize,
    settle: bool,
) -> PassOutcome {
    let first_unsent = *first_unacked + state.acks.len();
    for (idx, msg) in state.messages.iter().enumerate().skip(first_unsent) {
        if is_stopping() {
            return PassOutcome::Cancelled;
        }
        match publisher.send(&msg.subject, &msg.id, &msg.payload).await {
            Ok(ack) => state.acks.push(ack),
            Err(source) => return PassOutcome::Failed { index: idx, source },
        }
    }
    if !settle {
        return PassOutcome::Complete;
    }

    for ack in state.acks.drain(..) {
        let idx = *first_unacked;
        let duplicate = match publisher.settle(ack).await {
            Ok(duplicate) => duplicate,
            Err(source) => return PassOutcome::Failed { index: idx, source },
        };
        *first_unacked += 1;
        state.tally.published += 1;
        if duplicate {
            state.tally.deduped += 1;
            tracing::debug!(
                target: "wamn_cdc_reader",
                id = state.messages[idx].id,
                "redelivery deduped by the stream"
            );
        }
    }
    state.messages.clear();
    if let Some(first_failure) = state.first_failure.take()
        && std::mem::take(&mut state.batch_stalled)
    {
        state.settled_stall_time =
            Some(state.settled_stall_time.unwrap_or_default() + first_failure.elapsed());
    }
    PassOutcome::Complete
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::future::{poll_fn, ready};
    use std::pin::pin;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
    use std::task::{Context, Poll, Waker};

    struct Input<'a> {
        frames: VecDeque<ReplicationFrame<RowImage>>,
        confirmed: &'a AtomicU64,
        commit_ready: Option<&'a AtomicBool>,
    }

    impl ReplicationInput for Input<'_> {
        type Row = RowImage;

        fn next_frame(
            &mut self,
        ) -> impl Future<Output = Result<Option<ReplicationFrame<Self::Row>>, SessionFailure>> + Send
        {
            poll_fn(|_| {
                if matches!(self.frames.front(), Some(ReplicationFrame::Commit { .. }))
                    && self.commit_ready.is_some_and(|ready| !ready.load(Relaxed))
                {
                    return Poll::Pending;
                }
                Poll::Ready(Ok(self.frames.pop_front()))
            })
        }

        fn relation_classification(
            &mut self,
            _: &str,
            _: u32,
        ) -> impl Future<Output = Result<RelationClassification, SessionFailure>> + Send {
            ready(Ok(RelationClassification::Entity {
                package_id: "orders".parse().unwrap(),
                entity_id: "order".into(),
            }))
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

    #[derive(Default)]
    struct Publisher {
        sent: Mutex<Vec<SentRow>>,
        settled: AtomicUsize,
        retry_ordinal: Option<u64>,
        last_failed: AtomicBool,
        last_ready: AtomicBool,
        refuse_payload: bool,
    }

    struct SentRow {
        ordinal: u64,
        causation: Option<Causation>,
    }

    const PAYLOAD_LIMIT: usize = 1024 * 1024;

    impl EventPublisher for Publisher {
        type Ack = u64;

        fn payload_limit(&self, _: &str) -> usize {
            PAYLOAD_LIMIT
        }

        fn is_payload_error(&self, _: &anyhow::Error) -> bool {
            self.refuse_payload
        }

        fn send(
            &self,
            _: &str,
            id: &str,
            payload: &Bytes,
        ) -> impl Future<Output = anyhow::Result<Self::Ack>> + Send {
            let (_, ordinal) = id.rsplit_once(':').unwrap();
            let ordinal = ordinal.parse().unwrap();
            let SourceEvent::Cdc(event) = SourceEvent::decode(payload).unwrap();
            self.sent.lock().unwrap().push(SentRow {
                ordinal,
                causation: event.causation,
            });
            ready(if self.refuse_payload {
                Err(anyhow::anyhow!("payload refused"))
            } else {
                Ok(ordinal)
            })
        }

        async fn settle(&self, ack: Self::Ack) -> anyhow::Result<bool> {
            if self.retry_ordinal == Some(ack) {
                anyhow::ensure!(self.last_failed.swap(true, Relaxed), "ack unavailable");
                poll_fn(|_| {
                    if self.last_ready.load(Relaxed) {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                })
                .await;
            }
            self.settled.fetch_add(1, Relaxed);
            Ok(false)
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

    #[test]
    fn confirmation_waits_for_every_ack_and_retry_resumes_at_first_unacked_row() {
        assert_confirmation_after_retry(2, 0);
        assert_confirmation_after_retry(MAX_IN_FLIGHT + 1, MAX_IN_FLIGHT);
    }

    fn assert_confirmation_after_retry(row_count: usize, settled_before_commit: usize) {
        let confirmed = AtomicU64::new(1);
        let commit_ready = AtomicBool::new(false);
        let commit_end = 42;
        let last_ordinal = (row_count - 1) as u64;
        let mut input = Input {
            frames: [
                begin(41),
                row(),
                ReplicationFrame::Keepalive { wal_end: 35 },
            ]
            .into_iter()
            .chain((1..row_count).map(|_| row()))
            .chain([ReplicationFrame::Commit {
                commit_lsn: 41,
                end_lsn: commit_end,
            }])
            .collect(),
            confirmed: &confirmed,
            commit_ready: Some(&commit_ready),
        };
        let config = reader_config();
        let publisher = Publisher {
            retry_ordinal: Some(last_ordinal),
            ..Publisher::default()
        };
        let retry = async |_| {
            assert_eq!(confirmed.load(Relaxed), 1);
            false
        };
        let mut reader = pin!(drain(&mut input, &config, &publisher, &|| false, &retry));
        let mut context = Context::from_waker(Waker::noop());
        assert!(reader.as_mut().poll(&mut context).is_pending());
        assert_eq!(publisher.settled.load(Relaxed), settled_before_commit);
        assert!(
            publisher
                .sent
                .lock()
                .unwrap()
                .iter()
                .map(|row| row.ordinal)
                .eq(0..=last_ordinal)
        );
        assert_eq!(confirmed.load(Relaxed), 1);

        commit_ready.store(true, Relaxed);
        assert!(reader.as_mut().poll(&mut context).is_pending());
        assert!(
            publisher
                .sent
                .lock()
                .unwrap()
                .iter()
                .map(|row| row.ordinal)
                .eq((0..=last_ordinal).chain([last_ordinal]))
        );
        assert_eq!(confirmed.load(Relaxed), 1);

        publisher.last_ready.store(true, Relaxed);
        let Poll::Ready(outcome) = reader.poll(&mut context) else {
            panic!("reader still pending after all acknowledgements settled");
        };
        outcome.result.unwrap();
        assert_eq!(confirmed.load(Relaxed), commit_end);
    }

    #[test]
    fn mismatched_commit_reopens_without_confirmation() {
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
            commit_ready: None,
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

    #[test]
    fn late_causation_does_not_stamp_later_rows() {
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
            commit_ready: None,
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

    fn prepare_test_message(envelope: Envelope, replica_key: &[Arc<str>]) -> PreparedMsg {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: VecDeque::new(),
            confirmed: &confirmed,
            commit_ready: None,
        };
        let mut prepared = pin!(prepare_message(
            &mut input,
            1,
            envelope,
            "subject".into(),
            "id".into(),
            PAYLOAD_LIMIT,
            replica_key,
        ));
        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(result) = prepared.as_mut().poll(&mut context) else {
            panic!("preparing an event with a ready source must settle");
        };
        result.unwrap()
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

    #[test]
    fn a_large_key_or_a_broker_size_refusal_stops_without_retry_or_confirmation() {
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
                commit_ready: None,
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
