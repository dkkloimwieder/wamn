//! PostgreSQL input for the event reader.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use pg_walstream::{
    CancellationToken, ChangeEvent, ColumnValue, EventType, LogicalReplicationStream,
    RelationColumn, ReplicationError, ReplicationStreamConfig, RetryConfig, RowData,
    SharedLsnFeedback, StreamingMode,
};
use postgres_protocol::escape::escape_identifier;
use sqlx::{
    ConnectOptions as _, Connection as _, PgConnection, Row as _, postgres::PgConnectOptions,
};
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};
use wamn_event::reader::{
    RelationClassification, ReplicationFrame, ReplicationInput, SessionFailure, SessionFate,
};
use wamn_event::{Image, Op, UnavailableColumn, valid_subject_token};
use wamn_package::manifest::{CDC_EXCLUSION_TABLE, ENTITY_TABLE};
use wamn_postgres::ConnectionInput;

const RETENTION_POLL_INTERVAL: Duration = Duration::from_secs(30);
const RETENTION_WARNING_MINIMUM_BYTES: i64 = 256 << 20;
const STATUS_INTERVAL: Duration = Duration::from_secs(5);
const PAUSED_FEEDBACK_INTERVAL: Duration = Duration::from_millis(500);
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
const REPLICATION_WAIT_LIMIT: Duration = Duration::from_secs(120);
// A queued frame can wait for the reader to finish a publish and other I/O.
const PUBLISH_WAIT: Duration = Duration::from_secs(300);
const FRAME_DELIVERY_LIMIT: Duration = PUBLISH_WAIT.saturating_add(REPLICATION_WAIT_LIMIT);

#[derive(Debug, Default)]
pub(crate) struct Progress(Mutex<Positions>);

#[derive(Debug)]
struct Positions {
    received: u64,
    confirmed: u64,
    last_advance: Instant,
    waiting_since: Option<Instant>,
}

impl Default for Positions {
    fn default() -> Self {
        Self {
            received: 0,
            confirmed: 0,
            last_advance: Instant::now(),
            waiting_since: None,
        }
    }
}

impl Progress {
    pub(crate) fn restart(&self, confirmed: u64) {
        *self.0.lock().expect("CDC progress lock poisoned") = Positions {
            received: confirmed,
            confirmed,
            ..Positions::default()
        };
    }

    pub(crate) fn receive(&self, position: u64) {
        let mut positions = self.0.lock().expect("CDC progress lock poisoned");
        positions.received = positions.received.max(position);
        if positions.received > positions.confirmed {
            positions.waiting_since.get_or_insert_with(Instant::now);
        }
    }

    pub(crate) fn confirm(&self, position: u64) {
        let mut positions = self.0.lock().expect("CDC progress lock poisoned");
        if position > positions.confirmed {
            let now = Instant::now();
            positions.confirmed = position;
            positions.last_advance = now;
            positions.waiting_since = (position < positions.received).then_some(now);
        }
    }

    pub(crate) fn confirmed_age(&self) -> Duration {
        let positions = self.0.lock().expect("CDC progress lock poisoned");
        positions.last_advance.elapsed()
    }

    pub(crate) fn stalled(&self, timeout: Duration) -> bool {
        let positions = self.0.lock().expect("CDC progress lock poisoned");
        positions
            .waiting_since
            .is_some_and(|since| since.elapsed() >= timeout)
    }
}

/// A verified connection and progress shared by one reader's sessions.
pub struct ReplicationSource {
    options: PgConnectOptions,
    replication_url: String,
    name: String,
    progress: Arc<Progress>,
}

impl fmt::Debug for ReplicationSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplicationSource")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl ReplicationSource {
    /// Wait for the provisioned replication position and prepare its connection.
    pub async fn prepare<'a>(
        input: impl Into<ConnectionInput<'a>>,
        name: String,
    ) -> anyhow::Result<Self> {
        let options = wait_for_replication(input.into(), &name).await?;
        let mut input = options.to_url_lossy();
        // SQLx adds a certificate-file prefix and a statement-cache setting.
        // The replication client expects libpq connection options.
        let pairs: Vec<_> = input
            .query_pairs()
            .filter(|(name, _)| name != "statement-cache-capacity")
            .map(|(name, value)| {
                let value = if matches!(name.as_ref(), "sslrootcert" | "sslcert" | "sslkey")
                    && let Some(path) = value.strip_prefix("file: ")
                {
                    path.to_owned()
                } else {
                    value.into_owned()
                };
                (name.into_owned(), value)
            })
            .collect();
        input.query_pairs_mut().clear().extend_pairs(pairs);
        // libpq expects percent-encoded spaces in file paths.
        if let Some(query) = input.query().filter(|query| query.contains('+')) {
            input.set_query(Some(&query.replace('+', "%20")));
        }
        Ok(Self {
            options,
            replication_url: input.into(),
            name,
            progress: Arc::new(Progress::default()),
        })
    }

    async fn connect(&self) -> anyhow::Result<PgConnection> {
        wamn_postgres::connect(ConnectionInput::Options(Box::new(self.options.clone()))).await
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Monitor WAL retention on a separate query connection until cancelled.
    pub fn start_monitor(self: &Arc<Self>, token: CancellationToken) {
        let source = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                if let Err(error) = poll_retention(&source).await {
                    tracing::warn!(
                        target: "wamn::event_reader",
                        { "slot" = %source.name, error = %error },
                        "slot-headroom poll failed (transient) — will retry"
                    );
                }
                tokio::select! {
                    () = token.cancelled() => return,
                    () = tokio::time::sleep(RETENTION_POLL_INTERVAL) => {}
                }
            }
        });
    }

    pub(crate) fn progress(&self) -> &Arc<Progress> {
        &self.progress
    }

    /// Open a session on the existing publication and replication position.
    pub async fn open(
        &self,
        token: CancellationToken,
    ) -> Result<ReplicationSession<'_>, SessionFailure> {
        // A replication error can also mean a timeline change or a busy slot.
        // Only PostgreSQL's current retention state establishes loss.
        let result = open_session(self, token).await;
        if let Err(mut failure) = result {
            if matches!(
                failure.source.downcast_ref::<ReplicationError>(),
                Some(ReplicationError::ReplicationSlot(_))
            ) {
                let lost = async {
                    let mut client = self.connect().await?;
                    let usable = sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS (SELECT FROM pg_catalog.pg_replication_slots
                         WHERE slot_name = $1 AND confirmed_flush_lsn IS NOT NULL
                         AND invalidation_reason IS NULL AND wal_status IS DISTINCT FROM 'lost')",
                    )
                    .bind(&self.name)
                    .fetch_one(&mut client)
                    .await?;
                    anyhow::Ok(!usable)
                };
                if matches!(
                    tokio::time::timeout(QUERY_TIMEOUT, lost).await,
                    Ok(Ok(true))
                ) {
                    failure.fate = SessionFate::CaptureGap;
                }
            }
            return Err(failure);
        }
        result
    }
}

/// An open replication session with its source identity and timeline history.
pub struct ReplicationSession<'a> {
    source: &'a ReplicationSource,
    events: mpsc::Receiver<ChangeEvent>,
    connection: Option<JoinHandle<Result<(), ReplicationError>>>,
    disconnected: CancellationToken,
    token: CancellationToken,
    feedback: Arc<SharedLsnFeedback>,
    identity: pg_walstream::ServerIdentity,
    history: Vec<pg_walstream::TimelineSwitch>,
    relations: HashMap<u32, Relation>,
}

struct Relation {
    columns: Vec<RelationColumn>,
    replica_key: Arc<[Arc<str>]>,
}

impl Relation {
    fn unavailable(&self, old: Option<&RowData>, new: Option<&RowData>) -> Vec<UnavailableColumn> {
        let mut unavailable = Vec::new();
        // pg_walstream skips unchanged TOAST values. A key-only old tuple
        // carries only replica identity values. FULL marks every column as key.
        for (image, row) in [(Image::Old, old), (Image::New, new)] {
            let Some(row) = row else { continue };
            if row.len() == self.columns.len() {
                continue;
            }
            for column in &self.columns {
                if (image == Image::New || column.is_key) && row.get(&column.name).is_none() {
                    unavailable.push(UnavailableColumn {
                        image,
                        column: column.name.to_string(),
                    });
                }
            }
        }
        unavailable
    }
}

impl fmt::Debug for ReplicationSession<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplicationSession")
            .field("source", self.source)
            .finish_non_exhaustive()
    }
}

impl ReplicationSession<'_> {
    pub(crate) fn disconnected(&self) -> CancellationToken {
        self.disconnected.clone()
    }

    async fn next_event(&mut self) -> Result<ChangeEvent, ReplicationError> {
        if let Some(event) = self.events.recv().await {
            return Ok(event);
        }
        let Some(task) = self.connection.take() else {
            return Err(ReplicationError::Cancelled(
                "replication connection closed".into(),
            ));
        };
        match task.await {
            Ok(Err(error)) => Err(error),
            Ok(Ok(())) => Err(ReplicationError::Cancelled(
                "replication connection closed".into(),
            )),
            Err(error) => Err(ReplicationError::ReplicationConnection(error.to_string())),
        }
    }

    /// Stop reading and send the final confirmed position.
    pub async fn shutdown(&mut self) {
        self.token.cancel();
        if let Some(mut task) = self.connection.take() {
            // Allow the pump's final feedback and stop requests to time out.
            match tokio::time::timeout(QUERY_TIMEOUT * 2, &mut task).await {
                Ok(Err(error)) => tracing::warn!(%error, "CDC replication task ended"),
                Err(_) => {
                    task.abort();
                    tracing::warn!("Timed out waiting for CDC replication shutdown");
                }
                Ok(Ok(_)) => {}
            }
        }
    }

    fn row(
        &self,
        op: Op,
        schema: Arc<str>,
        table: Arc<str>,
        relation_oid: u32,
        old: Option<RowData>,
        new: Option<RowData>,
    ) -> Result<ReplicationFrame<RowData>, SessionFailure> {
        let relation = self.relations.get(&relation_oid).ok_or_else(|| {
            session_failure(ReplicationError::Protocol(format!(
                "CDC row arrived without a relation frame for OID {relation_oid}"
            )))
        })?;
        Ok(ReplicationFrame::Row {
            op,
            schema,
            table,
            relation_oid,
            unavailable: relation.unavailable(old.as_ref(), new.as_ref()),
            old,
            new,
            replica_key: Arc::clone(&relation.replica_key),
        })
    }
}

impl ReplicationInput for ReplicationSession<'_> {
    type Row = RowData;

    async fn next_frame(&mut self) -> Result<Option<ReplicationFrame<Self::Row>>, SessionFailure> {
        loop {
            let event = match self.next_event().await {
                Ok(event) => event,
                Err(ReplicationError::Cancelled(_)) => return Ok(None),
                Err(error) => return Err(session_failure(error)),
            };
            let frame = match event.event_type {
                EventType::Begin {
                    transaction_id,
                    commit_timestamp,
                    final_lsn,
                } => ReplicationFrame::Begin {
                    txid: transaction_id,
                    commit_ts: commit_timestamp,
                    commit_lsn: final_lsn.value(),
                },
                EventType::Commit {
                    commit_lsn,
                    end_lsn,
                    ..
                } => ReplicationFrame::Commit {
                    commit_lsn: commit_lsn.value(),
                    end_lsn: end_lsn.value(),
                },
                EventType::Insert {
                    schema,
                    table,
                    relation_oid,
                    data,
                } => self.row(Op::Insert, schema, table, relation_oid, None, Some(data))?,
                EventType::Update {
                    schema,
                    table,
                    relation_oid,
                    old_data,
                    new_data,
                    ..
                } => self.row(
                    Op::Update,
                    schema,
                    table,
                    relation_oid,
                    old_data,
                    Some(new_data),
                )?,
                EventType::Delete {
                    schema,
                    table,
                    relation_oid,
                    old_data,
                    ..
                } => self.row(
                    Op::Delete,
                    schema,
                    table,
                    relation_oid,
                    Some(old_data),
                    None,
                )?,
                EventType::Message {
                    flags,
                    prefix,
                    content,
                    ..
                } => ReplicationFrame::Message {
                    flags,
                    prefix,
                    content,
                },
                EventType::Truncate { tables, .. } => ReplicationFrame::Truncate { tables },
                EventType::Keepalive { wal_end } => ReplicationFrame::Keepalive {
                    wal_end: wal_end.value(),
                },
                EventType::Relation {
                    relation_id,
                    columns,
                    ..
                } => {
                    let replica_key = columns
                        .iter()
                        .filter(|column| column.is_key)
                        .map(|column| Arc::clone(&column.name))
                        .collect();
                    self.relations.insert(
                        relation_id,
                        Relation {
                            columns,
                            replica_key,
                        },
                    );
                    continue;
                }
                EventType::Type { .. } | EventType::Origin { .. } => {
                    continue;
                }
                other => {
                    // Streaming and two-phase frames are disabled.
                    tracing::warn!(target: "wamn_cdc_reader", ?other, "unexpected replication frame — skipped");
                    continue;
                }
            };
            return Ok(Some(frame));
        }
    }

    async fn relation_classification(
        &mut self,
        schema: &str,
        relation_oid: u32,
    ) -> Result<RelationClassification, SessionFailure> {
        resolve_relation_classification(self.source, schema, relation_oid)
            .await
            .map_err(session_failure)
    }

    async fn key_columns(&mut self, relation_oid: u32) -> Result<Vec<String>, SessionFailure> {
        // pgoutput marks the replica identity, which can use a different index
        // from the primary key. It does not mark generated identity columns.
        let lookup = async {
            let mut client = self.source.connect().await?;
            let columns = sqlx::query_scalar(
                "SELECT attribute.attname::text FROM pg_catalog.pg_attribute AS attribute
                 WHERE attribute.attrelid = $1 AND attribute.attnum > 0 AND NOT attribute.attisdropped
                   AND (attribute.attidentity <> '' OR EXISTS (
                      SELECT FROM pg_catalog.pg_constraint AS pk
                      WHERE pk.conrelid = attribute.attrelid AND pk.contype = 'p'
                        AND attribute.attnum = ANY(pk.conkey)
                   ))",
            )
            .bind(sqlx::postgres::types::Oid(relation_oid))
            .fetch_all(&mut client)
            .await?;
            anyhow::Ok(columns)
        };
        tokio::time::timeout(QUERY_TIMEOUT, lookup)
            .await
            .map_err(anyhow::Error::from)
            .flatten()
            .map_err(|source| SessionFailure {
                fate: SessionFate::Reopen,
                source: source.context(format!(
                    "read CDC key columns for relation OID {relation_oid}"
                )),
            })
    }

    fn decode_row(
        row: &Self::Row,
    ) -> Result<serde_json::Map<String, serde_json::Value>, SessionFailure> {
        row_to_map(row).map_err(session_failure)
    }

    fn origin(&self, commit_lsn: u64) -> (u64, u32) {
        let timeline = self
            .history
            .iter()
            .find(|ancestor| commit_lsn < ancestor.switchpoint().value())
            .map_or(
                self.identity.timeline(),
                pg_walstream::TimelineSwitch::timeline,
            );
        (self.identity.system_id(), timeline)
    }

    fn confirmed_position(&self) -> u64 {
        self.feedback.get_feedback_lsn().0
    }

    fn confirm(&mut self, position: u64) {
        self.feedback.update_flushed_lsn(position);
        self.feedback.update_applied_lsn(position);
        self.source.progress.confirm(position);
    }
}

fn session_failure(error: ReplicationError) -> SessionFailure {
    SessionFailure {
        fate: classify(&error),
        source: error.into(),
    }
}

fn classify(e: &ReplicationError) -> SessionFate {
    match e {
        ReplicationError::Cancelled(_) => SessionFate::Cancelled,
        ReplicationError::Authentication(_)
        | ReplicationError::Config(_)
        | ReplicationError::PermanentConnection(_) => SessionFate::Fatal,
        ReplicationError::ReplicationSlot(_)
        | ReplicationError::Protocol(_)
        | ReplicationError::Buffer(_)
        | ReplicationError::TransientConnection(_)
        | ReplicationError::ReplicationConnection(_)
        | ReplicationError::Timeout(_)
        | ReplicationError::Io(_)
        | ReplicationError::StringConversion(_)
        | ReplicationError::Deserialize(_)
        | ReplicationError::Backend(_)
        | ReplicationError::StreamStopped(_) => SessionFate::Reopen,
    }
}

/// Resolve one WAL relation OID against the two closed package classifications:
/// a publishable entity or an explicitly excluded internal relation.
fn relation_classification_lookup_sql(schema: &str) -> String {
    let schema = escape_identifier(schema);
    format!(
        "SELECT entity.package_id AS entity_package_id, entity.entity_id, \
                excluded.package_id AS excluded_package_id, excluded.relation_id \
           FROM (SELECT $1::oid AS relation_oid) AS lookup \
           LEFT JOIN {schema}.{ENTITY_TABLE} AS entity USING (relation_oid) \
           LEFT JOIN {schema}.{CDC_EXCLUSION_TABLE} AS excluded USING (relation_oid)",
    )
}

/// Typed refusal emitted before an unmapped managed relation can reach NATS.
const UNMAPPED_MANAGED_RELATION_REFUSAL: &str = "cdc-unmapped-managed-relation";

/// Operator remedy paired with [`UNMAPPED_MANAGED_RELATION_REFUSAL`].
const UNMAPPED_MANAGED_RELATION_REMEDY: &str =
    "reconcile the installed package relation classifications before resuming CDC publication";

/// Resolve one relation OID to its package-owned CDC classification.
/// The CDC role can read both maps through a short-lived SQL connection.
/// A missing row or map returns a typed refusal.
/// A connection or query timeout causes a session reopen.
async fn resolve_relation_classification(
    source: &ReplicationSource,
    schema: &str,
    relation_oid: u32,
) -> Result<RelationClassification, ReplicationError> {
    let lookup = async {
        let mut client = source.connect().await.map_err(|e| {
            ReplicationError::TransientConnection(format!("relation-map connect: {e}"))
        })?;
        Ok::<_, ReplicationError>(
            sqlx::query(sqlx::AssertSqlSafe(relation_classification_lookup_sql(
                schema,
            )))
            .bind(sqlx::postgres::types::Oid(relation_oid))
            .fetch_one(&mut client)
            .await,
        )
    };
    match tokio::time::timeout(QUERY_TIMEOUT, lookup)
        .await
        .map_err(|_| {
            ReplicationError::TransientConnection(format!(
                "CDC relation map lookup timed out for relation OID {relation_oid}"
            ))
        })?? {
        Ok(row) => {
            let entity_package = row
                .try_get::<Option<String>, _>("entity_package_id")
                .map_err(|error| ReplicationError::Config(error.to_string()))?
                .map(wamn_package::PackageName::try_from)
                .transpose()
                .map_err(|error| {
                    ReplicationError::Config(format!("decode entity_package_id: {error}"))
                })?;
            let entity_id = row
                .try_get::<Option<String>, _>("entity_id")
                .map_err(|error| ReplicationError::Config(error.to_string()))?;
            if entity_id
                .as_deref()
                .is_some_and(|id| !valid_subject_token(id))
            {
                return Err(ReplicationError::Config(format!(
                    "invalid CDC entity ID for relation OID {relation_oid}"
                )));
            }
            let excluded_package = row
                .try_get::<Option<String>, _>("excluded_package_id")
                .map_err(|error| ReplicationError::Config(error.to_string()))?
                .map(wamn_package::PackageName::try_from)
                .transpose()
                .map_err(|error| {
                    ReplicationError::Config(format!("decode excluded_package_id: {error}"))
                })?;
            let excluded_relation = row
                .try_get::<Option<String>, _>("relation_id")
                .map_err(|error| ReplicationError::Config(error.to_string()))?;
            match (
                entity_package,
                entity_id,
                excluded_package,
                excluded_relation,
            ) {
                (Some(package_id), Some(entity_id), None, None) => {
                    Ok(RelationClassification::Entity {
                        package_id,
                        entity_id,
                    })
                }
                (None, None, Some(package_id), Some(excluded_id)) => {
                    Ok(RelationClassification::Excluded {
                        package_id,
                        relation_id: excluded_id,
                    })
                }
                (None, None, None, None) => Err(ReplicationError::Config(format!(
                    "{UNMAPPED_MANAGED_RELATION_REFUSAL}: schema={schema:?} relation_oid={relation_oid}; remedy: {UNMAPPED_MANAGED_RELATION_REMEDY}"
                ))),
                _ => Err(ReplicationError::Config(format!(
                    "{UNMAPPED_MANAGED_RELATION_REFUSAL}: schema={schema:?} relation_oid={relation_oid} has conflicting classifications; remedy: {UNMAPPED_MANAGED_RELATION_REMEDY}"
                ))),
            }
        }
        Err(error)
            if error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref()
                == Some("42P01") =>
        {
            Err(ReplicationError::Config(format!(
                "{UNMAPPED_MANAGED_RELATION_REFUSAL}: schema={schema:?} has incomplete CDC relation maps; remedy: {UNMAPPED_MANAGED_RELATION_REMEDY}"
            )))
        }
        Err(e) => Err(ReplicationError::TransientConnection(format!(
            "relation-map lookup: {e}"
        ))),
    }
}

/// Convert a pgoutput row to a map of column names to JSON strings or nulls.
/// The relation metadata identifies unchanged TOAST columns omitted from `RowData`.
///
/// A value with invalid UTF-8 causes a fatal configuration error.
/// The reader exits and leaves the replication position unchanged.
fn row_to_map(
    row: &RowData,
) -> Result<serde_json::Map<String, serde_json::Value>, ReplicationError> {
    let mut map = serde_json::Map::with_capacity(row.len());
    for (name, value) in row.iter() {
        let v = match value {
            ColumnValue::Null => serde_json::Value::Null,
            other => {
                let s = std::str::from_utf8(other.as_bytes()).map_err(|e| {
                    ReplicationError::Config(format!(
                        "non-UTF-8 value in column {name} ({e}). Change data capture requires \
                         UTF-8 text. Check the source database encoding."
                    ))
                })?;
                serde_json::Value::String(s.to_owned())
            }
        };
        map.insert(name.to_string(), v);
    }
    Ok(map)
}

#[derive(Debug)]
pub(crate) struct MissingSlot;

impl fmt::Display for MissingSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("replication slot did not appear before the startup deadline")
    }
}

async fn wait_for_replication(
    input: ConnectionInput<'_>,
    name: &str,
) -> anyhow::Result<PgConnectOptions> {
    let mut missing = false;
    let wait = async {
        let options = wamn_postgres::connect_options(input).await?;
        let mut client = PgConnection::connect_with(&options).await?;
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_catalog.pg_replication_slots WHERE slot_name = $1)",
        )
        .bind(name)
        .fetch_one(&mut client)
        .await?
        {
            missing = true;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        anyhow::Ok(options)
    };
    replication_wait(
        "read replication slot during startup",
        REPLICATION_WAIT_LIMIT,
        wait,
    )
    .await
    .map_err(|error| {
        let error = anyhow::Error::new(error);
        if missing {
            error.context(MissingSlot)
        } else {
            error
        }
    })?
    .with_context(|| format!("read replication slot {name} during startup"))
}

async fn replication_wait<T>(
    operation: &'static str,
    limit: Duration,
    future: impl Future<Output = T>,
) -> Result<T, tokio::time::error::Elapsed> {
    let mut future = std::pin::pin!(future);
    let started = tokio::time::Instant::now();
    let warn_at = started + Duration::from_secs(30);
    if let Ok(result) = tokio::time::timeout_at(warn_at, &mut future).await {
        return Ok(result);
    }
    tracing::warn!(operation, "CDC replication wait exceeded 30 seconds");
    tokio::time::timeout_at(started + limit, future).await
}

async fn open_session(
    source: &ReplicationSource,
    token: CancellationToken,
) -> Result<ReplicationSession<'_>, SessionFailure> {
    let url = replication_url(&source.replication_url)
        .map_err(|e| session_failure(ReplicationError::Config(e.to_string())))?;
    let cfg = ReplicationStreamConfig::new(
        source.name.clone(),
        source.name.clone(),
        2,
        // PostgreSQL sends only committed transactions and spills large ones
        // to disk. Begin gives the reader the position for each event ID.
        StreamingMode::Off,
        STATUS_INTERVAL,
        Duration::from_secs(30),
        Duration::from_secs(30),
        RetryConfig {
            max_attempts: 5,
            initial_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(60),
            multiplier: 2.0,
            max_duration: Duration::from_secs(300),
            jitter: true,
        },
    )
    // Deliver the `wamn.causation` message that the plugin emits before rows.
    .with_messages(true)
    .with_existing_slot_required(true);
    let mut stream = LogicalReplicationStream::new(&url, cfg)
        .await
        .map_err(session_failure)?;
    let identity = *stream.server_identity();
    let history = stream.timeline_history().await.map_err(session_failure)?;
    // Read the position on the connection that will start replication.
    let confirmed = stream
        .slot_confirmed_flush_lsn()
        .await
        .map_err(session_failure)?
        .context("replication slot is missing a confirmed position")
        .map_err(|source| SessionFailure {
            fate: SessionFate::CaptureGap,
            source,
        })?
        .value();
    stream
        .start(Some(confirmed))
        .await
        .map_err(session_failure)?;
    let feedback = Arc::clone(&stream.shared_lsn_feedback);
    feedback.update_flushed_lsn(confirmed);
    source.progress.restart(confirmed);
    let progress = Arc::clone(&source.progress);
    let (sender, events) = mpsc::channel(1);
    let disconnected = CancellationToken::new();
    let disconnected_guard = disconnected.clone().drop_guard();
    let pump_token = token.clone();
    let connection = tokio::spawn(async move {
        let _signal = disconnected_guard;
        let result = pump(&mut stream, &sender, &pump_token, &progress).await;
        if pump_token.is_cancelled() {
            let _ = tokio::time::timeout(QUERY_TIMEOUT, stream.stop()).await;
        }
        if let Err(error) = &result {
            tracing::warn!(%error, "CDC replication connection ended");
        }
        result
    });
    Ok(ReplicationSession {
        source,
        events,
        connection: Some(connection),
        disconnected,
        token,
        feedback,
        identity,
        history,
        relations: HashMap::new(),
    })
}

async fn pump(
    stream: &mut LogicalReplicationStream,
    sender: &mpsc::Sender<ChangeEvent>,
    token: &CancellationToken,
    progress: &Progress,
) -> Result<(), ReplicationError> {
    let mut reported = stream.shared_lsn_feedback.get_flushed_lsn();
    loop {
        let confirmed = stream
            .shared_lsn_feedback
            .get_flushed_lsn()
            .min(stream.current_lsn());
        if confirmed > reported {
            send_feedback(stream).await?;
            reported = confirmed;
        }
        let read = replication_wait(
            "read PostgreSQL stream",
            REPLICATION_WAIT_LIMIT,
            stream.next_event(token),
        )
        .await
        .map_err(|_| ReplicationError::Timeout("read PostgreSQL stream".into()))?;
        let event = match read {
            Err(ReplicationError::Cancelled(_)) => return Ok(()),
            result => result?,
        };
        // Record pending input before a full channel can pause this task.
        match &event.event_type {
            EventType::Begin { final_lsn, .. } => progress.receive(final_lsn.value()),
            EventType::Commit { end_lsn, .. } => progress.receive(end_lsn.value()),
            EventType::Keepalive { wal_end } => progress.receive(wal_end.value()),
            _ => {}
        }
        // A broker wait can fill the channel. Keep reporting the confirmed
        // position without buffering more WAL in that case.
        let deliver = async {
            loop {
                tokio::select! {
                    biased;
                    () = token.cancelled() => return Ok(false),
                    permit = sender.reserve() => {
                        let Ok(permit) = permit else { return Ok(false) };
                        permit.send(event);
                        return Ok(true);
                    }
                    () = tokio::time::sleep(PAUSED_FEEDBACK_INTERVAL) => {
                        let confirmed = stream.shared_lsn_feedback.get_flushed_lsn().min(stream.current_lsn());
                        send_feedback(stream).await?;
                        reported = confirmed;
                    }
                }
            }
        };
        if !wait_for_frame_delivery(deliver).await? {
            return Ok(());
        }
    }
}

async fn wait_for_frame_delivery(
    deliver: impl Future<Output = Result<bool, ReplicationError>>,
) -> Result<bool, ReplicationError> {
    replication_wait("deliver replication frame", FRAME_DELIVERY_LIMIT, deliver)
        .await
        .map_err(|_| ReplicationError::Timeout("deliver replication frame".into()))?
}

async fn send_feedback(stream: &mut LogicalReplicationStream) -> Result<(), ReplicationError> {
    tokio::time::timeout(QUERY_TIMEOUT, stream.send_feedback())
        .await
        .map_err(|_| ReplicationError::Timeout("send CDC feedback".into()))?
}

impl Drop for ReplicationSession<'_> {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

/// WAL retention health from `pg_replication_slots`.
/// A low `safe_wal_size` warns while `wal_status` is still `reserved`.
#[derive(Debug, PartialEq, Eq)]
enum RetentionHealth {
    /// `reserved` with headroom above the warn minimum.
    Healthy,
    /// The remaining WAL budget is low or the retention status is unknown.
    HeadroomLow,
    /// `extended` means PostgreSQL retains WAL beyond `max_wal_size`.
    Extended,
    /// `unreserved` means PostgreSQL can remove WAL at the next checkpoint.
    Unreserved,
    /// `lost` means the replication slot can no longer capture changes.
    Lost,
}

/// Classify WAL retention by `wal_status`.
/// Check the `safe_wal_size` threshold while the status is `reserved`.
fn classify_retention(wal_status: &str, safe_wal_size: Option<i64>) -> RetentionHealth {
    match wal_status {
        "reserved" => match safe_wal_size {
            Some(n) if n < RETENTION_WARNING_MINIMUM_BYTES => RetentionHealth::HeadroomLow,
            _ => RetentionHealth::Healthy,
        },
        "extended" => RetentionHealth::Extended,
        "unreserved" => RetentionHealth::Unreserved,
        "lost" => RetentionHealth::Lost,
        _ => RetentionHealth::HeadroomLow,
    }
}

/// Poll WAL retention over a query connection and emit its health and progress.
async fn poll_retention(source: &ReplicationSource) -> anyhow::Result<()> {
    let lookup = async {
        let mut client = source.connect().await.context("slot-monitor connect")?;
        sqlx::query(
            "SELECT wal_status::text, safe_wal_size, \
                 (pg_current_wal_lsn() - restart_lsn)::bigint \
                 FROM pg_replication_slots WHERE slot_name = $1",
        )
        .bind(&source.name)
        .fetch_optional(&mut client)
        .await
        .context("slot-monitor query")
    };
    let row = tokio::time::timeout(QUERY_TIMEOUT, lookup)
        .await
        .context("WAL retention poll timed out")??;
    let confirmed_lsn_age_seconds = source.progress.confirmed_age().as_secs();
    let Some(row) = row else {
        tracing::error!(
            target: "wamn::event_reader",
            event = "CDC_SLOT_MISSING",
            "slot" = source.name.as_str(),
            confirmed_lsn_age_seconds,
            "replication slot missing. Start CDC capture gap recovery."
        );
        return Ok(());
    };
    let wal_status: Option<String> = row.get(0);
    let safe_wal_size: Option<i64> = row.get(1);
    let lag_bytes: Option<i64> = row.get(2);
    let status = wal_status.as_deref().unwrap_or("unknown");
    match classify_retention(status, safe_wal_size) {
        RetentionHealth::Healthy => tracing::info!(
            target: "wamn::event_reader", event = "cdc_slot_health", "slot" = source.name.as_str(), wal_status = status,
            slot_safe_wal_bytes = ?safe_wal_size, slot_wal_lag_bytes = ?lag_bytes,
            confirmed_lsn_age_seconds, "slot headroom healthy"
        ),
        RetentionHealth::HeadroomLow => tracing::warn!(
            target: "wamn::event_reader", event = "CDC_SLOT_WAL_LOW", "slot" = source.name.as_str(), wal_status = status,
            slot_safe_wal_bytes = ?safe_wal_size, slot_wal_lag_bytes = ?lag_bytes,
            confirmed_lsn_age_seconds,
            "slot WAL headroom low — still reserved; act BEFORE it leaves reserved"
        ),
        RetentionHealth::Extended => tracing::warn!(
            target: "wamn::event_reader", event = "CDC_SLOT_WAL_EXTENDED", "slot" = source.name.as_str(), wal_status = status,
            slot_safe_wal_bytes = ?safe_wal_size, slot_wal_lag_bytes = ?lag_bytes,
            confirmed_lsn_age_seconds,
            "slot past max_wal_size — retained only by max_slot_wal_keep_size"
        ),
        RetentionHealth::Unreserved => tracing::error!(
            target: "wamn::event_reader", event = "CDC_SLOT_WAL_UNRESERVED", "slot" = source.name.as_str(), wal_status = status,
            slot_safe_wal_bytes = ?safe_wal_size, slot_wal_lag_bytes = ?lag_bytes,
            confirmed_lsn_age_seconds,
            "PostgreSQL can remove WAL needed by the replication slot at the next checkpoint. \
             Restore change capture and preserve the slot."
        ),
        RetentionHealth::Lost => tracing::error!(
            target: "wamn::event_reader", event = "CDC_SLOT_INVALIDATED", "slot" = source.name.as_str(), wal_status = status,
            confirmed_lsn_age_seconds,
            "replication slot invalidated. Start CDC capture gap recovery."
        ),
    }
    Ok(())
}

fn replication_url(input: &str) -> anyhow::Result<String> {
    let mut input = url::Url::parse(input)?;
    input
        .query_pairs_mut()
        .append_pair("replication", "database");
    Ok(input.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_full_replication_channel_can_wait_out_publish_retries() {
        let (sender, mut receiver) = mpsc::channel(1);
        sender.try_send(1).unwrap();
        let receive = async {
            tokio::time::sleep(PUBLISH_WAIT).await;
            assert_eq!(receiver.recv().await, Some(1));
            assert_eq!(receiver.recv().await, Some(2));
        };
        let (sent, ()) = tokio::time::timeout(PUBLISH_WAIT + QUERY_TIMEOUT, async {
            tokio::join!(
                wait_for_frame_delivery(async { Ok(sender.send(2).await.is_ok()) }),
                receive,
            )
        })
        .await
        .unwrap();
        assert!(sent.unwrap());
    }

    #[test]
    fn relation_metadata_identifies_toast_without_marking_a_null_or_a_missing_old_image() {
        let relation = Relation {
            columns: [("id", true), ("memo", false), ("note", false)]
                .into_iter()
                .map(|(name, is_key)| RelationColumn {
                    name: name.into(),
                    is_key,
                    type_id: 25,
                    type_modifier: -1,
                })
                .collect(),
            replica_key: ["id".into()].into(),
        };
        let new = RowData::from_pairs(vec![
            ("id", ColumnValue::text("7")),
            ("note", ColumnValue::Null),
        ]);
        let unavailable = [UnavailableColumn {
            image: Image::New,
            column: "memo".into(),
        }];
        assert_eq!(relation.unavailable(None, Some(&new)), unavailable);

        let old = RowData::from_pairs(vec![("id", ColumnValue::text("6"))]);
        assert_eq!(relation.unavailable(Some(&old), Some(&new)), unavailable);
    }

    #[test]
    fn classify_routes_the_session_fates() {
        use ReplicationError::*;
        use SessionFate::{Fatal, Reopen};
        let cases = [
            (Protocol(String::new()), Reopen),
            (Buffer(String::new()), Reopen),
            (TransientConnection(String::new()), Reopen),
            (PermanentConnection(String::new()), Fatal),
            (ReplicationConnection(String::new()), Reopen),
            (Authentication(String::new()), Fatal),
            (ReplicationSlot(String::new()), Reopen),
            (Timeout(String::new()), Reopen),
            (Cancelled(String::new()), SessionFate::Cancelled),
            (Config("invalidated_at".into()), Fatal),
            (Io(std::io::Error::other("")), Reopen),
            (
                StringConversion(std::ffi::CString::new(b"\0").unwrap_err()),
                Reopen,
            ),
            (Deserialize(String::new()), Reopen),
            (Backend(String::new()), Reopen),
            (StreamStopped(0_u64.into()), Reopen),
        ];
        for (error, expected) in cases {
            assert_eq!(classify(&error), expected, "{error:?}");
        }
    }

    #[test]
    fn row_to_map_refuses_non_utf8_rather_than_corrupting() {
        // Invalid UTF-8 causes a fatal configuration error.
        let row = RowData::from_pairs(vec![
            ("id", ColumnValue::text("7")),
            (
                "bad",
                ColumnValue::text_bytes(bytes::Bytes::from_static(&[0xff, 0xfe])),
            ),
        ]);
        let err = row_to_map(&row).expect_err("non-UTF-8 must not map lossily");
        assert!(matches!(err, ReplicationError::Config(_)));
        assert_eq!(classify(&err), SessionFate::Fatal);
    }
}
