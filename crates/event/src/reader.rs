//! Read committed row changes into the environment event stream.
//! A transaction advances only after every broker acknowledgement settles.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, VecDeque, hash_map::Entry};
use std::fmt;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::{FuturesOrdered, StreamExt as _};
use wamn_package::{PackageName, manifest::CONTROL_OWNED_RELATION_TABLES};
use wamn_registry::Triple;

use crate::{
    Causation, CdcIdentity, Envelope, Image, Op, SourceEvent, UnavailableColumn, msg_id, subject,
};

/// The changes captured by every CDC publication.
pub const CDC_PUBLISH: &str = "insert, update, delete";

/// How long JetStream retains CDC message IDs for deduplication.
pub const CDC_DUPLICATE_WINDOW: Duration = Duration::from_secs(120);

/// Maximum wait for the oldest outstanding publish before reopening replication.
pub const PUBLISH_WAIT: Duration = Duration::from_secs(300);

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
    Mapping { schema: Arc<str>, table: Arc<str> },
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

/// The broker acknowledged this event.
#[derive(Debug)]
pub struct Published {
    pub duplicate: bool,
}

pub trait EventPublisher: Sync {
    fn payload_limit(&self, id: &str) -> usize;
    fn is_payload_error(&self, error: &anyhow::Error) -> bool;
    fn is_capacity_error(&self, _: &anyhow::Error) -> bool {
        false
    }
    fn publish(
        &self,
        subject: &str,
        id: &str,
        payload: &Bytes,
    ) -> impl Future<Output = anyhow::Result<Published>> + Send;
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

/// Drain a session and confirm commits in order as their publishes settle.
pub async fn drain(
    input: &mut impl ReplicationInput,
    args: &ReaderConfig,
    publisher: &impl EventPublisher,
    ready: &AtomicBool,
    is_stopping: &impl Fn() -> bool,
    wait_for_stop: impl Future<Output = ()>,
) -> DrainOutcome {
    let mut summary = DrainSummary::default();
    let result = drain_frames(
        input,
        args,
        publisher,
        ready,
        is_stopping,
        wait_for_stop,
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
    ready: &AtomicBool,
    is_stopping: &impl Fn() -> bool,
    wait_for_stop: impl Future<Output = ()>,
    summary: &mut DrainSummary,
) -> Result<(), SessionFailure> {
    let mut txn = None;
    let mut wait_for_stop = std::pin::pin!(wait_for_stop);
    let mut relation_classifications: HashMap<u32, RelationClassification> = HashMap::new();
    let mut last_begin_lsn = None;
    let mut keepalive = None;

    // Poll every publish independently, but release acknowledgements in WAL order.
    let mut pending = FuturesOrdered::new();
    let mut commits = Commits::default();
    let mut shutdown_deadline = None;
    let mut publish_deadline = None;
    loop {
        if shutdown_deadline.is_none() && is_stopping() {
            shutdown_deadline = Some(tokio::time::Instant::now() + SHUTDOWN_ACK_WAIT);
        }
        if pending.is_empty() {
            if shutdown_deadline.is_some() && txn.is_none() {
                return Ok(());
            }
            if let Some(wal_end) = keepalive.take()
                && shutdown_deadline.is_none()
                && txn.is_none()
                && wal_end > input.confirmed_position()
            {
                input.confirm(wal_end);
            }
        }
        let frame = tokio::select! {
            biased;
            () = &mut wait_for_stop, if shutdown_deadline.is_none() => {
                shutdown_deadline = Some(tokio::time::Instant::now() + SHUTDOWN_ACK_WAIT);
                continue;
            }
            () = wait_for_deadline(shutdown_deadline) => return Ok(()),
            () = wait_for_deadline(publish_deadline) => {
                ready.store(false, Ordering::Relaxed);
                return Err(WaitExpired { operation: "wait for publish progress" }.into());
            }
            Some(reply) = pending.next(), if !pending.is_empty() => {
                let ack: Published = reply?;
                publish_deadline = (!pending.is_empty()).then(|| tokio::time::Instant::now() + PUBLISH_WAIT);
                summary.published += 1;
                summary.deduped += u64::from(ack.duplicate);
                commits.confirm(input, summary, ready);
                continue;
            }
            frame = wait_for("read replication frame", input.next_frame()),
                if pending.len() < MAX_IN_FLIGHT && keepalive.is_none()
                && (shutdown_deadline.is_none() || txn.is_some()) => frame?,
        };
        let Some(frame) = frame? else {
            txn = None;
            shutdown_deadline
                .get_or_insert_with(|| tokio::time::Instant::now() + SHUTDOWN_ACK_WAIT);
            continue;
        };
        if (shutdown_deadline.is_some() || is_stopping())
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

                commits.queue(
                    end_lsn,
                    transaction,
                    summary.published + pending.len() as u64,
                );
                commits.confirm(input, summary, ready);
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
            // Map writes precede later changes in WAL, even for an unchanged OID.
            relation_classifications.clear();
            continue;
        }
        let classification = classify_relation(
            input,
            &mut relation_classifications,
            &schema,
            relation_oid,
            &table,
        )
        .await
        .map_err(|mut error| {
            if error.fate == SessionFate::Fatal {
                error.fate = SessionFate::Mapping {
                    schema,
                    table: Arc::clone(&table),
                };
            }
            error
        })?;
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
                let id = msg_id(&args.target.project, &args.target.env, &identity);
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

                let limit = publisher.payload_limit(&message.id);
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
                if pending.is_empty() {
                    publish_deadline = Some(tokio::time::Instant::now() + PUBLISH_WAIT);
                }
                pending.push_back(publish_event(publisher, message, args.stall_threshold));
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
        () = tokio::time::sleep_until(started + IO_LIMIT) => Err(WaitExpired { operation }),
        result = future => Ok(result),
    }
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
const MAX_IN_FLIGHT: usize = 256;

/// One row event prepared for publication.
struct PreparedEvent {
    subject: String,
    id: String,
    payload: Bytes,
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
        Ok(Self {
            subject,
            id,
            payload: payload.into(),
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

#[derive(Default)]
struct Commits {
    pending: VecDeque<PendingCommit>,
}

struct PendingCommit {
    events_through_commit: u64,
    end_lsn: u64,
    count: u64,
    excluded: BTreeMap<String, u64>,
}

impl Commits {
    fn queue(&mut self, end_lsn: u64, txn: Txn, events_through_commit: u64) {
        // Transactions without captured rows share the same acknowledgement.
        if let Some(last) = self.pending.back_mut()
            && last.events_through_commit == events_through_commit
        {
            last.end_lsn = end_lsn;
            last.count += 1;
            merge_relation_counts(&mut last.excluded, txn.excluded_by_relation);
        } else {
            self.pending.push_back(PendingCommit {
                events_through_commit,
                end_lsn,
                count: 1,
                excluded: txn.excluded_by_relation,
            });
        }
    }
    fn confirm(
        &mut self,
        input: &mut impl ReplicationInput,
        summary: &mut DrainSummary,
        ready: &AtomicBool,
    ) {
        while self
            .pending
            .front()
            .is_some_and(|commit| commit.events_through_commit <= summary.published)
        {
            let Some(commit) = self.pending.pop_front() else {
                break;
            };
            let has_exclusions = !commit.excluded.is_empty();
            merge_relation_counts(&mut summary.excluded_by_relation, commit.excluded);
            input.confirm(commit.end_lsn);
            if summary.commits == 0 {
                ready.store(true, Ordering::Relaxed);
            }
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

async fn publish_event(
    publisher: &impl EventPublisher,
    message: PreparedEvent,
    threshold: Duration,
) -> Result<Published, SessionFailure> {
    let mut stall = PublishStall::default();
    let mut delay = Duration::from_millis(500);
    loop {
        let result = wait_for(
            "publish CDC event",
            publisher.publish(&message.subject, &message.id, &message.payload),
        )
        .await;
        let error = match result {
            Ok(Ok(ack)) => {
                stall.recovered();
                return Ok(ack);
            }
            Ok(Err(error)) if publisher.is_payload_error(&error) => {
                return Err(payload_refusal(&message, error));
            }
            Ok(Err(error)) => error,
            Err(error) => error.into(),
        };
        stall.report(
            &message.subject,
            &message.id,
            &error,
            threshold,
            publisher.is_capacity_error(&error),
        );
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

#[derive(Default)]
struct PublishStall {
    first_failure: Option<tokio::time::Instant>,
    retries: u64,
    reported: bool,
}

impl PublishStall {
    fn report(
        &mut self,
        subject: &str,
        id: &str,
        error: &anyhow::Error,
        threshold: Duration,
        capacity: bool,
    ) {
        self.retries += 1;
        let elapsed = self
            .first_failure
            .get_or_insert_with(tokio::time::Instant::now)
            .elapsed();
        if !self.reported {
            self.reported = elapsed >= threshold;
            if !capacity {
                report_retry(subject, id, error, self.retries, elapsed, threshold);
            } else if self.reported {
                tracing::warn!(
                    target: "wamn::event_reader",
                    event = "CDC_PUBLISH_STALLED",
                    subject,
                    id,
                    publish_retries = self.retries,
                    publish_stall_seconds = elapsed.as_secs(),
                    "Waiting for JetStream capacity. The reader holds the replication position."
                );
            }
        }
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

fn payload_refusal(msg: &PreparedEvent, error: anyhow::Error) -> SessionFailure {
    SessionFailure {
        fate: SessionFate::Fatal,
        source: error.context(format!(
            "broker refused CDC event {} on {} due to its size",
            msg.id, msg.subject
        )),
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
            "Publish unacknowledged. The reader holds the LSN and retries this event."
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
    use std::future::{pending, poll_fn, ready};
    use std::pin::{Pin, pin};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::task::{Context, Poll, Waker};

    const UNAVAILABLE_RELATION: u32 = u32::MAX;
    const CHANGED_RELATION: u32 = u32::MAX - 2;
    const UNMAPPED_RELATION: u32 = u32::MAX - 1;

    struct Input<'a> {
        frames: VecDeque<ReplicationFrame<RowImage>>,
        confirmed: &'a AtomicU64,
        hold_open: bool,
        late_frame: Option<&'a mut tokio::sync::oneshot::Receiver<ReplicationFrame<RowImage>>>,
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
                    let result = std::task::ready!(Pin::new(&mut **late).poll(cx));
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
            ready(
                if oid == CHANGED_RELATION && self.confirmed_position() >= 44 {
                    Ok(RelationClassification::Excluded {
                        package_id: "orders".parse().unwrap(),
                        relation_id: "former_source".into(),
                    })
                } else if oid == UNMAPPED_RELATION {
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
                },
            )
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
        held: Option<AtomicU64>,
        stalled_commit: Option<u64>,
        refuse_payload: bool,
        fail_once: Option<usize>,
        completed: Mutex<Vec<usize>>,
        wake: tokio::sync::Notify,
    }

    struct SentRow {
        id: String,
        ordinal: u64,
        causation: Option<Causation>,
    }

    const PAYLOAD_LIMIT: usize = 1024 * 1024;

    impl Publisher {
        fn release(&self) {
            self.held.as_ref().unwrap().store(u64::MAX, Relaxed);
            self.wake.notify_waiters();
        }
    }

    impl EventPublisher for Publisher {
        fn payload_limit(&self, _: &str) -> usize {
            PAYLOAD_LIMIT
        }
        fn is_payload_error(&self, _: &anyhow::Error) -> bool {
            self.refuse_payload
        }
        async fn publish(&self, _: &str, id: &str, payload: &Bytes) -> anyhow::Result<Published> {
            let SourceEvent::Cdc(event) = SourceEvent::decode(payload).unwrap();
            let n = {
                let mut sent = self.sent.lock().unwrap();
                sent.push(SentRow {
                    id: id.into(),
                    ordinal: event.identity.row_ordinal,
                    causation: event.causation,
                });
                sent.len()
            };
            anyhow::ensure!(!self.refuse_payload, "payload refused");
            anyhow::ensure!(self.fail_once != Some(n), "stream full");
            if let Some(held) = &self.held
                && (held.load(Relaxed) == 0 || held.load(Relaxed) == n as u64)
            {
                self.wake.notified().await;
            }
            if let Some(stalled) = self.stalled_commit {
                if event.identity.commit_lsn == stalled {
                    return pending().await;
                }
                tokio::time::sleep(IO_LIMIT / 2).await;
            }
            self.completed.lock().unwrap().push(n);
            Ok(Published { duplicate: false })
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
    async fn later_acknowledgements_wait_for_every_row_of_the_first_commit() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: [
                begin(41),
                row(),
                row(),
                commit(41),
                begin(43),
                row(),
                commit(43),
            ]
            .into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            held: Some(AtomicU64::new(2)),
            ..Default::default()
        };
        let config = reader_config();
        let ready = AtomicBool::new(true);
        let mut reader = pin!(drain(
            &mut input,
            &config,
            &publisher,
            &ready,
            &|| false,
            pending()
        ));
        assert!(futures_util::poll!(&mut reader).is_pending());
        assert_eq!(*publisher.completed.lock().unwrap(), [1, 3]);
        assert_eq!(confirmed.load(Relaxed), 1);
        publisher.release();
        reader.await.result.unwrap();
        assert_eq!(confirmed.load(Relaxed), 44);
    }

    #[tokio::test(start_paused = true)]
    async fn a_middle_failure_retries_only_the_missing_event() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(3).collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            fail_once: Some(2),
            ..Default::default()
        };
        let config = reader_config();
        let ready = AtomicBool::new(true);
        let mut reader = pin!(drain(
            &mut input,
            &config,
            &publisher,
            &ready,
            &|| false,
            pending()
        ));
        assert!(futures_util::poll!(&mut reader).is_pending());
        assert_eq!(*publisher.completed.lock().unwrap(), [1, 3]);
        assert_eq!(confirmed.load(Relaxed), 42);
        reader.await.result.unwrap();
        assert_eq!(confirmed.load(Relaxed), 46);
        let sent = publisher.sent.lock().unwrap();
        assert_eq!(sent[1].id, sent[3].id);
        assert_eq!(*publisher.completed.lock().unwrap(), [1, 3, 4]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_timed_out_publish_keeps_its_id_and_holds_the_position() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(1)
                .chain([ReplicationFrame::Keepalive { wal_end: 43 }])
                .collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher {
            held: Some(AtomicU64::new(1)),
            ..Default::default()
        };
        let config = reader_config();
        let ready = AtomicBool::new(true);
        let mut reader = pin!(drain(
            &mut input,
            &config,
            &publisher,
            &ready,
            &|| false,
            pending()
        ));
        assert!(futures_util::poll!(&mut reader).is_pending());
        tokio::time::advance(IO_LIMIT).await;
        // The reply and the expired timer are both ready on the next poll.
        publisher.release();
        assert!(futures_util::poll!(&mut reader).is_pending());
        assert_eq!(confirmed.load(Relaxed), 1);
        reader.await.result.unwrap();
        let sent = publisher.sent.lock().unwrap();
        assert_eq!(sent[0].id, sent[1].id);
        assert_eq!(confirmed.load(Relaxed), 43);
    }

    #[tokio::test(start_paused = true)]
    async fn later_replies_and_a_keepalive_cannot_hide_a_stalled_first_publish() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(3)
                .chain([ReplicationFrame::Keepalive { wal_end: 47 }])
                .collect(),
            confirmed: &confirmed,
            hold_open: true,
            late_frame: None,
        };
        let publisher = Publisher {
            stalled_commit: Some(41),
            ..Publisher::default()
        };
        let ready = AtomicBool::new(true);
        let outcome = tokio::time::timeout(
            PUBLISH_WAIT + Duration::from_secs(1),
            drain(
                &mut input,
                &reader_config(),
                &publisher,
                &ready,
                &|| false,
                pending(),
            ),
        )
        .await
        .unwrap();
        let completed = publisher.completed.lock().unwrap();
        assert!(completed.contains(&2) && completed.contains(&3));
        assert_eq!(outcome.result.unwrap_err().fate, SessionFate::Reopen);
        assert!(!ready.load(Relaxed));
        assert_eq!(confirmed.load(Relaxed), 1);
    }

    #[tokio::test]
    async fn unacknowledged_events_limit_reads_across_transactions() {
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: transactions(MAX_IN_FLIGHT as u64 + 1)
                .chain([ReplicationFrame::Keepalive {
                    wal_end: 42 + MAX_IN_FLIGHT as u64 * 2,
                }])
                .collect(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let config = reader_config();
        let publisher = Publisher {
            held: Some(AtomicU64::new(0)),
            ..Publisher::default()
        };

        let ready = AtomicBool::new(true);
        let mut reader = pin!(drain(
            &mut input,
            &config,
            &publisher,
            &ready,
            &|| false,
            pending()
        ));
        let mut context = Context::from_waker(Waker::noop());
        assert!(reader.as_mut().poll(&mut context).is_pending());
        assert_eq!(publisher.sent.lock().unwrap().len(), MAX_IN_FLIGHT);
        assert_eq!(confirmed.load(Relaxed), 1);

        publisher.release();
        let Poll::Ready(outcome) = reader.poll(&mut context) else {
            panic!("confirmation must resume when acknowledgements arrive");
        };
        outcome.result.unwrap();
        assert_eq!(outcome.commits, MAX_IN_FLIGHT as u64 + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_waits_for_the_open_commit_and_its_ack() {
        let confirmed = AtomicU64::new(1);
        let (send_commit, mut commit_frame) = tokio::sync::oneshot::channel();
        let mut input = Input {
            frames: [begin(41), row()].into(),
            confirmed: &confirmed,
            hold_open: true,
            late_frame: Some(&mut commit_frame),
        };
        let publisher = Publisher {
            held: Some(AtomicU64::new(0)),
            ..Publisher::default()
        };
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let config = reader_config();
        let ready = AtomicBool::new(true);
        let mut reader = pin!(drain(
            &mut input,
            &config,
            &publisher,
            &ready,
            &|| false,
            async {
                stopped.await.unwrap();
            }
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
        publisher.release();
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
            held: Some(AtomicU64::new(0)),
            ..Publisher::default()
        };
        let outcome = tokio::time::timeout(
            SHUTDOWN_ACK_WAIT + Duration::from_secs(1),
            drain(
                &mut input,
                &reader_config(),
                &publisher,
                &AtomicBool::new(true),
                &|| false,
                pending(),
            ),
        )
        .await
        .unwrap();
        outcome.result.unwrap();
        assert_eq!(confirmed.load(Relaxed), 1);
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
            &AtomicBool::new(true),
            &|| false,
            pending(),
        )
        .await;
        assert_eq!(outcome.result.unwrap_err().fate, SessionFate::Reopen);
        assert_eq!(publisher.sent.lock().unwrap().len(), 1);
        assert_eq!(confirmed.load(Relaxed), 1);
    }

    #[tokio::test]
    async fn a_map_change_excludes_the_cached_table_and_preserves_other_row_ordinals() {
        let changed = || {
            let mut change = row();
            if let ReplicationFrame::Row { relation_oid, .. } = &mut change {
                *relation_oid = CHANGED_RELATION;
            }
            change
        };
        let mut mapping = row();
        if let ReplicationFrame::Row {
            table,
            relation_oid,
            ..
        } = &mut mapping
        {
            *table = wamn_package::manifest::CDC_EXCLUSION_TABLE.into();
            *relation_oid = 2;
        }
        let confirmed = AtomicU64::new(1);
        let mut input = Input {
            frames: [
                begin(41),
                changed(),
                commit(41),
                begin(43),
                mapping,
                commit(43),
                begin(45),
                changed(),
                row(),
                commit(45),
            ]
            .into(),
            confirmed: &confirmed,
            hold_open: false,
            late_frame: None,
        };
        let publisher = Publisher::default();
        drain(
            &mut input,
            &reader_config(),
            &publisher,
            &AtomicBool::new(true),
            &|| false,
            pending(),
        )
        .await
        .result
        .unwrap();
        let sent = publisher.sent.lock().unwrap();
        assert_eq!(
            sent.iter().map(|event| event.ordinal).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(confirmed.load(Relaxed), 46);
    }

    #[tokio::test]
    async fn failed_relation_resolution_holds_the_open_commit() {
        for (oid, fate) in [
            (
                UNMAPPED_RELATION,
                SessionFate::Mapping {
                    schema: "orders".into(),
                    table: "orders".into(),
                },
            ),
            (UNAVAILABLE_RELATION, SessionFate::Reopen),
        ] {
            let confirmed = AtomicU64::new(1);
            let mut unresolved = row();
            if let ReplicationFrame::Row { relation_oid, .. } = &mut unresolved {
                *relation_oid = oid;
            }
            let mut input = Input {
                frames: [begin(41), row(), unresolved, commit(41)].into(),
                confirmed: &confirmed,
                hold_open: false,
                late_frame: None,
            };
            let outcome = drain(
                &mut input,
                &reader_config(),
                &Publisher::default(),
                &AtomicBool::new(true),
                &|| false,
                pending(),
            )
            .await;
            assert_eq!(outcome.result.unwrap_err().fate, fate);
            assert_eq!(confirmed.load(Relaxed), 1);
        }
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

        let ready = AtomicBool::new(true);
        let mut reader = pin!(drain(
            &mut input,
            &config,
            &publisher,
            &ready,
            &|| false,
            pending()
        ));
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

        let ready = AtomicBool::new(true);
        let mut reader = pin!(drain(
            &mut input,
            &config,
            &publisher,
            &ready,
            &|| false,
            pending()
        ));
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

            let ready = AtomicBool::new(true);
            let mut reader = pin!(drain(
                &mut input,
                &config,
                &publisher,
                &ready,
                &|| false,
                pending()
            ));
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
