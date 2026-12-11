//! Publication ownership and bounded reads of the stored replay prefix.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use async_nats::header::{
    HeaderMap, NATS_EXPECTED_LAST_SEQUENCE, NATS_EXPECTED_LAST_SUBJECT_SEQUENCE,
    NATS_EXPECTED_STREAM, NATS_MESSAGE_ID, NATS_MESSAGE_TTL,
};
use async_nats::jetstream::stream::{RawMessageErrorKind, Stream};
use bytes::Bytes;
use futures_util::{StreamExt as _, stream};
use wamn_event::{
    CdcIdentity, SourceEvent,
    reader::{
        MAX_BATCH_EVENTS, MAX_UNCONFIRMED_BATCHES, MAX_UNCONFIRMED_EVENTS, ReplayEvent,
        ReplayPrefix,
    },
    verified_source_event_id,
};
use wamn_registry::{Triple, name};

use super::JetStreamPublisher;
use super::batch::BATCH_ID;

pub(super) const EXPECTED_WRITER_SUBJECT: &str = "Nats-Expected-Last-Subject-Sequence-Subject";
const CLAIM: &[u8] = b"claim";
const GAP: &[u8] = b"gap";
const RECOVERED: &str = "recovered:";
pub(super) const BATCH_END: &[u8] = b"batch-end:1:";

// Each batch adds one control record. Allow 16 intervening claims and one boundary.
const READ_LIMIT: u64 = (MAX_UNCONFIRMED_EVENTS + MAX_UNCONFIRMED_BATCHES + 17) as u64;
const PARALLEL_READS: usize = 16;
/// Time allowed to acquire ownership and verify the retained suffix.
pub const CAPTURE_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct WriterCandidate {
    authorization: u64,
    tail: u64,
    gap: bool,
}

impl WriterCandidate {
    /// Whether the latest control record requires operator recovery.
    pub fn has_gap(&self) -> bool {
        self.gap
    }
}

#[derive(Debug)]
pub(super) struct Writer {
    pub(super) subject: String,
    pub(super) sequence: AtomicU64,
}

impl Writer {
    pub(super) fn sequence(&self) -> u64 {
        self.sequence.load(Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub(super) struct WriterRevoked;

impl std::fmt::Display for WriterRevoked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CDC publication ownership ended")
    }
}

impl std::error::Error for WriterRevoked {}

impl JetStreamPublisher {
    /// Read the comparison values before trying to acquire the PostgreSQL slot.
    pub async fn writer_candidate(&self, target: &Triple) -> anyhow::Result<WriterCandidate> {
        let stream = self
            .js
            .get_stream(&self.stream)
            .await
            .context("read CDC stream")?;
        let control = read_writer(&stream, &writer_subject(target)).await?;
        Ok(WriterCandidate {
            authorization: control.as_ref().map_or(0, |record| record.sequence),
            tail: stream.cached_info().state.last_sequence,
            gap: control.is_some_and(|record| record.payload.as_ref() == GAP),
        })
    }

    /// Claim publication after acquiring the PostgreSQL slot. A candidate is used once.
    pub async fn claim_writer(
        &self,
        target: &Triple,
        candidate: WriterCandidate,
    ) -> anyhow::Result<Self> {
        ensure!(!candidate.has_gap(), "CDC capture gap requires recovery");
        let subject = writer_subject(target);
        let sequence = self
            .write_control(
                &subject,
                candidate.authorization,
                Some(candidate.tail),
                Bytes::from_static(CLAIM),
            )
            .await?;
        ensure!(
            candidate.tail.checked_add(1) == Some(sequence),
            "unexpected CDC writer sequence"
        );
        Ok(Self {
            js: self.js.clone(),
            stream: self.stream.clone(),
            max_payload: self.max_payload,
            writer: Some(Writer {
                subject,
                sequence: AtomicU64::new(sequence),
            }),
        })
    }

    pub fn writer_sequence(&self) -> u64 {
        self.writer
            .as_ref()
            .expect("publication ownership")
            .sequence()
    }

    /// Read the unconfirmed suffix immediately before the writer's claim.
    /// Return the expected row identities in PostgreSQL delivery order.
    pub async fn replay_prefix(
        &self,
        target: &Triple,
        confirmed: u64,
        origin: impl Fn(u64) -> (u64, u32) + Send,
    ) -> anyhow::Result<ReplayPrefix> {
        let writer = self.writer.as_ref().expect("publication ownership");
        let stream = self
            .js
            .get_stream_no_info(&self.stream)
            .await
            .context("open CDC stream")?;
        let last = writer.sequence() - 1;
        let first = last.saturating_sub(READ_LIMIT - 1).max(1);
        let requests = stream::iter((first..=last).rev()).map(|sequence| {
            let stream = &stream;
            async move {
                stream
                    .get_raw_message(sequence)
                    .await
                    .context("read stored CDC sequence")
            }
        });
        let mut replies = std::pin::pin!(requests.buffered(PARALLEL_READS));
        let mut prefix = ReplayPrefix::default();
        let mut next = None;
        let mut batch_end = None;
        let mut batch_id = None;
        let mut legacy_rows = 0_usize;
        while let Some(message) = replies.next().await {
            let message = message?;
            if message.subject.as_str() == writer.subject {
                ensure!(batch_end.is_none(), "CDC batch is missing its last event");
                if message.payload.as_ref() == CLAIM {
                    continue;
                }
                ensure!(
                    message.payload.as_ref() != GAP,
                    "CDC capture gap requires recovery"
                );
                if let Some(encoded) = message.payload.strip_prefix(BATCH_END) {
                    let identity: CdcIdentity =
                        serde_json::from_slice(encoded).context("decode CDC batch end")?;
                    check_order(identity, next, &origin)?;
                    // Only an atomically written batch end certifies earlier
                    // stream order. A legacy event cannot establish that boundary.
                    if identity.commit_lsn < confirmed {
                        return Ok(prefix);
                    }
                    record_batch_end(&mut prefix, identity.commit_lsn)?;
                    batch_end = Some(identity);
                    batch_id = Some(
                        message
                            .headers
                            .get(BATCH_ID)
                            .context("CDC batch ID is missing")?
                            .clone(),
                    );
                    legacy_rows = 0;
                    continue;
                }
                let reset = std::str::from_utf8(&message.payload)?
                    .strip_prefix(RECOVERED)
                    .context("unknown CDC writer record")?
                    .parse::<u64>()?;
                ensure!(
                    reset <= confirmed,
                    "CDC recovery position is ahead of PostgreSQL"
                );
                return Ok(prefix);
            }
            let SourceEvent::Cdc(event) = SourceEvent::decode(&message.payload)
                .map_err(|_| anyhow::anyhow!("stored event has an invalid CDC envelope"))?;
            let ids = message
                .headers
                .get_all(NATS_MESSAGE_ID)
                .map(async_nats::HeaderValue::as_str)
                .collect::<Vec<_>>();
            let identity = event.identity;
            ensure!(
                verified_source_event_id(&target.project, &target.env, &event, &ids).is_some(),
                "stored event has an invalid CDC identity"
            );
            ensure!(
                message.subject.as_str()
                    == wamn_event::subject(
                        &target.org,
                        &target.project,
                        &target.env,
                        &event.entity,
                        event.op
                    ),
                "stored CDC subject disagrees with its envelope"
            );
            check_order(identity, next, &origin)?;
            let in_batch = batch_id
                .as_ref()
                .is_some_and(|id| message.headers.get(BATCH_ID) == Some(id));
            ensure!(
                batch_end
                    .take()
                    .is_none_or(|end| end == identity && in_batch),
                "CDC batch end disagrees with its last event"
            );
            next = Some(identity);
            if identity.commit_lsn >= confirmed {
                ensure!(
                    prefix.events.len() < MAX_UNCONFIRMED_EVENTS,
                    "retained CDC events exceed the unconfirmed event limit"
                );
                if !in_batch {
                    // Older writers did not record batch ends.
                    if legacy_rows.is_multiple_of(MAX_BATCH_EVENTS) {
                        record_batch_end(&mut prefix, identity.commit_lsn)?;
                    }
                    legacy_rows += 1;
                }
                prefix.events.push_front(ReplayEvent {
                    identity,
                    subject: message.subject.to_string(),
                });
            }
        }
        ensure!(
            first == 1 && batch_end.is_none(),
            "retained CDC records do not reach the confirmed position"
        );
        Ok(prefix)
    }

    /// Record the gap for the recovery command and revoke the reader's grant.
    /// Each replacement still checks the actual PostgreSQL and stream records.
    pub async fn report_gap(&self) -> anyhow::Result<()> {
        let writer = self.writer.as_ref().expect("publication ownership");
        self.write_control(
            &writer.subject,
            writer.sequence(),
            None,
            Bytes::from_static(GAP),
        )
        .await?;
        Ok(())
    }

    pub(super) async fn check_writer(&self) -> anyhow::Result<()> {
        if let Some(writer) = &self.writer {
            let stream = self
                .js
                .get_stream_no_info(&self.stream)
                .await
                .context("open CDC stream")?;
            if read_writer(&stream, &writer.subject)
                .await?
                .map(|row| row.sequence)
                != Some(writer.sequence())
            {
                return Err(WriterRevoked.into());
            }
        }
        Ok(())
    }

    pub(crate) async fn gap_sequence(&self, target: &Triple) -> anyhow::Result<Option<u64>> {
        let stream = self
            .js
            .get_stream_no_info(&self.stream)
            .await
            .context("open CDC stream")?;
        Ok(read_writer(&stream, &writer_subject(target))
            .await?
            .filter(|message| message.payload.as_ref() == GAP)
            .map(|message| message.sequence))
    }

    pub(crate) async fn recovered(&self, target: &Triple, position: u64) -> anyhow::Result<()> {
        let candidate = self.writer_candidate(target).await?;
        self.write_control(
            &writer_subject(target),
            candidate.authorization,
            Some(candidate.tail),
            Bytes::from(format!("{RECOVERED}{position}")),
        )
        .await?;
        Ok(())
    }

    async fn write_control(
        &self,
        subject: &str,
        revision: u64,
        tail: Option<u64>,
        payload: Bytes,
    ) -> anyhow::Result<u64> {
        let mut headers = HeaderMap::new();
        keep_control(&mut headers);
        headers.insert(NATS_EXPECTED_STREAM, self.stream.as_str());
        headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, revision.to_string());
        if let Some(tail) = tail {
            headers.insert(NATS_EXPECTED_LAST_SEQUENCE, tail.to_string());
        }
        let ack = self
            .js
            .publish_with_headers(subject.to_owned(), headers, payload)
            .await
            .context("submit CDC writer update")?
            .await
            .context("acknowledge CDC writer update")?;
        Ok(ack.sequence)
    }
}

fn record_batch_end(prefix: &mut ReplayPrefix, commit_lsn: u64) -> anyhow::Result<()> {
    ensure!(
        prefix.batch_ends.len() < MAX_UNCONFIRMED_BATCHES,
        "retained CDC records exceed the unconfirmed batch limit"
    );
    prefix.batch_ends.push_front(commit_lsn);
    Ok(())
}

pub(super) fn keep_control(headers: &mut HeaderMap) {
    headers.insert(NATS_MESSAGE_TTL, "never");
}

fn check_order(
    identity: CdcIdentity,
    next: Option<CdcIdentity>,
    origin: &impl Fn(u64) -> (u64, u32),
) -> anyhow::Result<()> {
    ensure!(
        origin(identity.commit_lsn) == (identity.system_id, identity.timeline),
        "stored event comes from a different PostgreSQL history"
    );
    ensure!(
        next.is_none_or(|next| {
            (identity.commit_lsn, identity.row_ordinal) < (next.commit_lsn, next.row_ordinal)
        }),
        "stored CDC identities are out of order"
    );
    Ok(())
}

fn writer_subject(target: &Triple) -> String {
    name::capture_writer_subject(&target.org, &target.project, &target.env)
}

async fn read_writer<T>(
    stream: &Stream<T>,
    subject: &str,
) -> anyhow::Result<Option<async_nats::jetstream::message::StreamMessage>> {
    match stream.get_last_raw_message_by_subject(subject).await {
        Ok(message) => Ok(Some(message)),
        Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => Ok(None),
        Err(error) => Err(error).context("read CDC writer revision"),
    }
}
