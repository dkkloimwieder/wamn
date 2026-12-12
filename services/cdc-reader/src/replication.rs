//! PostgreSQL input for the event reader.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use pg_walstream::{
    CancellationToken, ChangeEvent, ColumnValue, EventType, LogicalReplicationStream, Lsn,
    RelationColumn, ReplicationError, ReplicationStreamConfig, RetryConfig, RowData,
    SharedLsnFeedback, StreamingMode,
};
use postgres_protocol::escape::escape_identifier;
use sqlx::{
    ConnectOptions as _, Connection as _, PgConnection, Row as _, postgres::PgConnectOptions,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::Instant,
};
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

/// A verified connection shared by one reader's sessions.
pub struct ReplicationSource {
    options: PgConnectOptions,
    replication_url: String,
    name: String,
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
            let mut last_advance = None;
            loop {
                if let Err(error) = poll_retention(&source, &mut last_advance).await {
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

    /// Open a session on the existing publication and replication position.
    pub async fn open(
        &self,
        token: CancellationToken,
    ) -> Result<ReplicationSession<'_>, SessionFailure> {
        // PostgreSQL can reject a start for several reasons. Only its retention
        // state establishes loss, regardless of the replication error type.
        let position = async {
            let mut client = self.connect().await?;
            let usable = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT FROM pg_catalog.pg_replication_slots
                 WHERE slot_name = $1 AND confirmed_flush_lsn IS NOT NULL
                 AND invalidation_reason IS NULL AND wal_status IS DISTINCT FROM 'lost')",
            )
            .bind(&self.name)
            .fetch_one(&mut client)
            .await?;
            anyhow::Ok(usable)
        };
        let usable = tokio::time::timeout(QUERY_TIMEOUT, position)
            .await
            .context("read replication position")
            .and_then(|result| result)
            .map_err(|source| SessionFailure {
                fate: SessionFate::Reopen,
                source,
            })?;
        if !usable {
            return Err(SessionFailure {
                fate: SessionFate::CaptureGap,
                source: anyhow::anyhow!("PostgreSQL replication position is unavailable"),
            });
        }
        open_session(self, token).await
    }
}

/// An open replication session with its source identity and timeline history.
pub struct ReplicationSession<'a> {
    source: &'a ReplicationSource,
    events: mpsc::Receiver<ChangeEvent>,
    connection: Option<JoinHandle<Result<(), ReplicationError>>>,
    disconnected: watch::Receiver<Option<String>>,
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
    pub(crate) fn disconnected(&self) -> watch::Receiver<Option<String>> {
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
        relations: &HashMap<u32, Relation>,
        op: Op,
        schema: Arc<str>,
        table: Arc<str>,
        relation_oid: u32,
        old: Option<RowData>,
        new: Option<RowData>,
    ) -> Result<ReplicationFrame<RowData>, SessionFailure> {
        let relation = relations.get(&relation_oid).ok_or_else(|| {
            session_failure(ReplicationError::Protocol(format!(
                "CDC row arrived without a relation frame for {schema}.{table} (OID {relation_oid})"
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
                } => Self::row(
                    &self.relations,
                    Op::Insert,
                    schema,
                    table,
                    relation_oid,
                    None,
                    Some(data),
                )?,
                EventType::Update {
                    schema,
                    table,
                    relation_oid,
                    old_data,
                    new_data,
                    ..
                } => Self::row(
                    &self.relations,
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
                } => Self::row(
                    &self.relations,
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
/// The reader retries and leaves the replication position unchanged.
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
    let deadline = tokio::time::Instant::now() + REPLICATION_WAIT_LIMIT;
    let wait = async {
        let options = wamn_postgres::connect_options(input).await?;
        let mut client = PgConnection::connect_with(&options).await?;
        wait_for_slot(deadline, async || {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM pg_catalog.pg_replication_slots WHERE slot_name = $1)",
            )
            .bind(name)
            .fetch_one(&mut client)
            .await
        })
        .await?;
        anyhow::Ok(options)
    };
    replication_wait(
        "read replication slot during startup",
        REPLICATION_WAIT_LIMIT,
        wait,
    )
    .await?
    .with_context(|| format!("read replication slot {name} during startup"))
}

async fn wait_for_slot(
    deadline: tokio::time::Instant,
    mut exists: impl AsyncFnMut() -> sqlx::Result<bool>,
) -> anyhow::Result<()> {
    let retry = Duration::from_secs(1);
    while !exists().await? {
        // Only a completed query can establish absence on the last poll.
        if tokio::time::Instant::now() + retry >= deadline {
            return Err(anyhow::anyhow!(MissingSlot));
        }
        tokio::time::sleep(retry).await;
    }
    Ok(())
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
    let (sender, events) = mpsc::channel(1);
    let (disconnect, disconnected) = watch::channel(None);
    let pump_token = token.clone();
    let connection = tokio::spawn(async move {
        let result = pump(&mut stream, &sender, &pump_token).await;
        if pump_token.is_cancelled() {
            let _ = tokio::time::timeout(QUERY_TIMEOUT, stream.stop()).await;
        }
        if let Err(error) = &result {
            let _ = disconnect.send(Some(error.to_string()));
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
) -> Result<(), ReplicationError> {
    let mut reported = stream.shared_lsn_feedback.get_flushed_lsn();
    loop {
        if confirmed_lsn(stream) > reported {
            reported = stream.report().await?;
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
        // A broker wait can fill the channel. Keep reporting the confirmed
        // position without buffering more WAL in that case.
        if !deliver_frame(sender, event, token, stream, &mut reported).await? {
            return Ok(());
        }
    }
}

pub(super) trait PausedFeedback {
    async fn report(&mut self) -> Result<u64, ReplicationError>;
}

impl PausedFeedback for LogicalReplicationStream {
    async fn report(&mut self) -> Result<u64, ReplicationError> {
        let confirmed = confirmed_lsn(self);
        tokio::time::timeout(QUERY_TIMEOUT, self.send_feedback())
            .await
            .map_err(|_| ReplicationError::Timeout("send CDC feedback".into()))??;
        Ok(confirmed)
    }
}

// The reader renews its deadline on publish progress and cancels the pump on exit.
pub(super) async fn deliver_frame<T>(
    sender: &mpsc::Sender<T>,
    event: T,
    token: &CancellationToken,
    feedback: &mut impl PausedFeedback,
    reported: &mut u64,
) -> Result<bool, ReplicationError> {
    let mut send = std::pin::pin!(sender.send(event));
    loop {
        tokio::select! {
            biased;
            () = token.cancelled() => return Ok(false),
            result = &mut send => return Ok(result.is_ok()),
            () = tokio::time::sleep(PAUSED_FEEDBACK_INTERVAL) => *reported = feedback.report().await?,
        }
    }
}

fn confirmed_lsn(stream: &LogicalReplicationStream) -> u64 {
    stream
        .shared_lsn_feedback
        .get_flushed_lsn()
        .min(stream.current_lsn())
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

// Only PostgreSQL can report which feedback reached the replication slot.
fn confirmation_age(last_advance: &mut Option<(Lsn, Instant)>, confirmed: Lsn) -> Duration {
    if let Some((previous, when)) = *last_advance
        && confirmed <= previous
    {
        return when.elapsed();
    }
    *last_advance = Some((confirmed, Instant::now()));
    Duration::ZERO
}

/// Poll WAL retention over a query connection and emit its health and progress.
async fn poll_retention(
    source: &ReplicationSource,
    last_advance: &mut Option<(Lsn, Instant)>,
) -> anyhow::Result<()> {
    let lookup = async {
        let mut client = source.connect().await.context("slot-monitor connect")?;
        sqlx::query(
            "SELECT wal_status::text, safe_wal_size, \
                 (pg_current_wal_lsn() - restart_lsn)::bigint, confirmed_flush_lsn::text \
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
    // Reader startup owns the single report for a missing or lost position.
    let Some(row) = row else {
        return Ok(());
    };
    let wal_status: Option<String> = row.get(0);
    let safe_wal_size: Option<i64> = row.get(1);
    let lag_bytes: Option<i64> = row.get(2);
    let confirmed_lsn_age_seconds = row
        .get::<Option<&str>, _>(3)
        .map(str::parse::<Lsn>)
        .transpose()?
        .map(|lsn| confirmation_age(last_advance, lsn).as_secs());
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
        RetentionHealth::Lost => {}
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

    #[test]
    fn missing_relation_reports_the_table_and_oid() {
        let Err(failure) = ReplicationSession::row(
            &HashMap::new(),
            Op::Insert,
            "sales".into(),
            "orders".into(),
            42,
            None,
            None,
        ) else {
            panic!("accepted a row without a relation");
        };
        let cause = failure.source.to_string();
        assert!(cause.contains("42"));
        assert!(cause.contains("orders"));
    }

    #[tokio::test(start_paused = true)]
    async fn confirmation_age_survives_reopens_until_postgres_advances() {
        let mut last_advance = None;
        assert_eq!(confirmation_age(&mut last_advance, Lsn(10)), Duration::ZERO);
        tokio::time::advance(Duration::from_hours(1)).await;
        assert_eq!(
            confirmation_age(&mut last_advance, Lsn(10)),
            Duration::from_hours(1)
        );
        assert_eq!(
            confirmation_age(&mut last_advance, Lsn(9)),
            Duration::from_hours(1)
        );
        assert_eq!(confirmation_age(&mut last_advance, Lsn(11)), Duration::ZERO);
        tokio::time::advance(RETENTION_POLL_INTERVAL).await;
        assert_eq!(
            confirmation_age(&mut last_advance, Lsn(11)),
            RETENTION_POLL_INTERVAL
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_slot_query_does_not_repeat_an_earlier_absence() {
        use crate::StartFailure;
        let deadline = tokio::time::Instant::now() + REPLICATION_WAIT_LIMIT;
        let mut first = true;
        let wait = wait_for_slot(deadline, async || {
            if std::mem::take(&mut first) {
                return Ok(false);
            }
            std::future::pending().await
        });
        let error = replication_wait("slot", REPLICATION_WAIT_LIMIT, wait)
            .await
            .unwrap_err();
        assert!(!first);
        assert_eq!(
            StartFailure::database(&error.into()),
            StartFailure::Database
        );
        let deadline = tokio::time::Instant::now() + REPLICATION_WAIT_LIMIT;
        let absent = wait_for_slot(deadline, async || Ok(false))
            .await
            .unwrap_err();
        assert_eq!(StartFailure::database(&absent), StartFailure::CaptureGap);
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
