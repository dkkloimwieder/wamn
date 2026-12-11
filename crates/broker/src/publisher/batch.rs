//! JetStream 2.12 atomic publishes on the project stream.

use std::{sync::atomic::Ordering, time::Duration};

use anyhow::{Context as _, ensure};
use async_nats::header::{
    HeaderMap, NATS_EXPECTED_LAST_SEQUENCE, NATS_EXPECTED_LAST_SUBJECT_SEQUENCE,
    NATS_EXPECTED_STREAM, NATS_MESSAGE_ID, NATS_MESSAGE_TTL,
};
use async_nats::jetstream::response::Response;
use serde::Deserialize;
use wamn_event::reader::{MAX_BATCH_EVENTS, PreparedEvent};

use super::{JetStreamPublisher, Writer, header_size};
use crate::events::SOURCE_EVENT_LIFETIME;
use crate::publisher::ownership::{BATCH_END, EXPECTED_WRITER_SUBJECT, keep_control};

pub(super) const BATCH_ID: &str = "Nats-Batch-Id";
const BATCH_SEQUENCE: &str = "Nats-Batch-Sequence";
const BATCH_COMMIT: &str = "Nats-Batch-Commit";
// JetStream 2.12 limits a batch ID to 64 bytes.
const MAX_BATCH_ID_BYTES: usize = 64;
const BATCH_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
struct BatchAck {
    stream: String,
    seq: u64,
    batch: String,
    count: usize,
}

impl BatchAck {
    fn accept(
        self,
        stream: &str,
        batch_id: &str,
        count: usize,
        writer: &Writer,
    ) -> anyhow::Result<u64> {
        ensure!(
            self.stream == stream && self.batch == batch_id && self.count == count,
            "JetStream acknowledged a different CDC batch",
        );
        // The batch committed the writer record at this sequence. Use it to
        // report a gap even if the reader rejects the sequence for publication.
        writer.sequence.store(self.seq, Ordering::Relaxed);
        Ok(self.seq)
    }
}

impl JetStreamPublisher {
    pub(super) fn atomic_payload_limit(&self, id: &str) -> usize {
        let writer = self.writer.as_ref().expect("publication ownership");
        let delimiter = b": \r\n".len();
        let batch_headers = BATCH_ID.len()
            + MAX_BATCH_ID_BYTES
            + BATCH_SEQUENCE.len()
            + MAX_BATCH_EVENTS.ilog10() as usize
            + 1
            + AsRef::<str>::as_ref(&NATS_MESSAGE_TTL).len()
            + SOURCE_EVENT_LIFETIME.as_secs().ilog10() as usize
            + 1
            + 3 * delimiter;
        let owner_headers = AsRef::<str>::as_ref(&NATS_EXPECTED_LAST_SUBJECT_SEQUENCE).len()
            + EXPECTED_WRITER_SUBJECT.len()
            + 2 * delimiter
            + writer.subject.len()
            + u64::MAX.ilog10() as usize
            + 1;
        // Any row can become the first row when a batch ends at a commit.
        self.max_payload.saturating_sub(
            header_size(&self.stream, id, u64::MAX, None) + batch_headers + owner_headers,
        )
    }

    pub(super) async fn publish_atomic(
        &self,
        events: &[PreparedEvent],
        expected_last: u64,
    ) -> anyhow::Result<u64> {
        tokio::time::timeout(BATCH_TIMEOUT, self.send_atomic(events, expected_last))
            .await
            .context("CDC atomic publish deadline")?
    }

    async fn send_atomic(
        &self,
        events: &[PreparedEvent],
        expected_last: u64,
    ) -> anyhow::Result<u64> {
        let writer = self.writer.as_ref().context("publication ownership")?;
        ensure!(
            (1..=MAX_BATCH_EVENTS).contains(&events.len()),
            "invalid CDC batch size"
        );
        let count = events.len() + 1;
        let client = self.js.client();
        let inbox = client.new_inbox();
        let (_, batch_id) = inbox.rsplit_once('.').context("CDC batch ID")?;
        ensure!(
            batch_id.len() <= MAX_BATCH_ID_BYTES,
            "CDC batch ID exceeds the broker limit"
        );
        let ttl = SOURCE_EVENT_LIFETIME.as_secs().to_string();
        for (index, event) in events.iter().enumerate() {
            let sequence = index + 1;
            let mut headers = HeaderMap::new();
            headers.insert(NATS_EXPECTED_STREAM, self.stream.as_str());
            headers.insert(NATS_MESSAGE_ID, event.id.as_str());
            headers.insert(NATS_MESSAGE_TTL, ttl.as_str());
            headers.insert(BATCH_ID, batch_id);
            headers.insert(BATCH_SEQUENCE, sequence.to_string());
            if index == 0 {
                headers.insert(NATS_EXPECTED_LAST_SEQUENCE, expected_last.to_string());
                headers.insert(
                    NATS_EXPECTED_LAST_SUBJECT_SEQUENCE,
                    writer.sequence().to_string(),
                );
                headers.insert(EXPECTED_WRITER_SUBJECT, writer.subject.as_str());
            }

            client
                .publish_with_headers(event.subject.clone(), headers, event.payload.clone())
                .await
                .context("stage CDC batch event")?;
        }

        // Renew the claim at the tail in the same commit. Byte limits can
        // remove the preceding claim, and age limits cannot remove this one.
        let mut headers = HeaderMap::new();
        headers.insert(NATS_EXPECTED_STREAM, self.stream.as_str());
        headers.insert(BATCH_ID, batch_id);
        headers.insert(BATCH_SEQUENCE, count.to_string());
        headers.insert(BATCH_COMMIT, "1");
        keep_control(&mut headers);
        let mut payload = BATCH_END.to_vec();
        serde_json::to_writer(&mut payload, &events[count - 2].identity)?;
        let reply = client
            .request_with_headers(writer.subject.clone(), headers, payload.into())
            .await
            .context("commit CDC batch")?;
        let ack: BatchAck = match serde_json::from_slice::<Response<_>>(&reply.payload)
            .context("decode CDC batch reply")?
        {
            Response::Ok(ack) => ack,
            Response::Err { error } => return Err(error).context("commit CDC batch"),
        };
        ack.accept(&self.stream, batch_id, count, writer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn a_batch_ack_updates_ownership_even_when_publication_checks_fail() {
        let writer = Writer {
            subject: String::new(),
            sequence: AtomicU64::new(10),
        };
        let ack = BatchAck {
            stream: "source".into(),
            seq: 13,
            batch: "batch".into(),
            count: 2,
        };
        // One event and the writer record were expected at 11 and 12.
        assert_eq!(ack.accept("source", "batch", 2, &writer).unwrap(), 13);
        assert_eq!(writer.sequence(), 13);
    }
}
