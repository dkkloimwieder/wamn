//! JetStream publishing for the change reader.

use anyhow::Context as _;
use async_nats::header::{
    HeaderMap, NATS_EXPECTED_LAST_MESSAGE_ID, NATS_EXPECTED_LAST_SEQUENCE, NATS_EXPECTED_STREAM,
    NATS_MESSAGE_ID,
};
use async_nats::jetstream;
use async_nats::jetstream::context::{PublishError, PublishErrorKind};
use bytes::Bytes;
use wamn_event::reader::{EventPublisher, PreparedEvent, Published};

mod batch;
mod ownership;
pub use ownership::{CAPTURE_CHECK_TIMEOUT, WriterCandidate};
use ownership::{Writer, WriterRevoked};

/// Publish captured rows to an expected JetStream stream.
#[derive(Debug)]
pub struct JetStreamPublisher {
    js: jetstream::Context,
    stream: String,
    max_payload: usize,
    writer: Option<Writer>,
}

impl JetStreamPublisher {
    pub fn new(client: async_nats::Client, stream: String) -> Self {
        let max_payload = client.max_payload();
        Self {
            js: jetstream::new(client),
            stream,
            max_payload,
            writer: None,
        }
    }
}

impl EventPublisher for JetStreamPublisher {
    type Ack = jetstream::context::PublishAckFuture;

    fn payload_limit(&self, id: &str, expected_last: u64, previous_id: Option<&str>) -> usize {
        self.max_payload
            .saturating_sub(header_size(&self.stream, id, expected_last, previous_id))
    }

    fn batch_payload_limit(&self, id: &str) -> usize {
        self.atomic_payload_limit(id)
    }

    async fn publish_batch(
        &self,
        events: &[PreparedEvent],
        expected_last: u64,
    ) -> anyhow::Result<u64> {
        self.publish_atomic(events, expected_last).await
    }

    fn is_payload_error(&self, error: &anyhow::Error) -> bool {
        error.chain().any(|source| {
            source
                .downcast_ref::<PublishError>()
                .is_some_and(|error| error.kind() == PublishErrorKind::MaxPayloadExceeded)
        }) || has_error_code(error, jetstream::ErrorCode::STREAM_MESSAGE_EXCEEDS_MAXIMUM)
    }

    fn is_sequence_error(&self, error: &anyhow::Error) -> bool {
        has_error_code(error, jetstream::ErrorCode::STREAM_WRONG_LAST_SEQUENCE)
            || has_error_code(
                error,
                jetstream::ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT,
            )
    }

    fn is_predecessor_error(&self, error: &anyhow::Error) -> bool {
        has_error_code(error, jetstream::ErrorCode::STREAM_WRONG_LAST_MESSAGE_ID)
    }

    fn is_duplicate_in_process(&self, error: &anyhow::Error) -> bool {
        has_error_code(
            error,
            jetstream::ErrorCode::STREAM_DUPLICATE_MESSAGE_CONFLICT,
        )
    }

    fn is_batch_refusal(&self, error: &anyhow::Error) -> bool {
        error.is::<jetstream::Error>()
    }

    fn is_revoked(&self, error: &anyhow::Error) -> bool {
        error.is::<WriterRevoked>()
    }

    async fn last_sequence(&self) -> anyhow::Result<u64> {
        self.check_writer().await?;
        let stream = self
            .js
            .get_stream(&self.stream)
            .await
            .context("stream info")?;
        Ok(stream.cached_info().state.last_sequence)
    }

    async fn send(
        &self,
        subject: &str,
        id: &str,
        payload: &Bytes,
        expected_last: u64,
        previous_id: Option<&str>,
    ) -> anyhow::Result<Self::Ack> {
        let mut headers = HeaderMap::new();
        headers.insert(NATS_MESSAGE_ID, id);
        headers.insert(NATS_EXPECTED_STREAM, self.stream.as_str());
        headers.insert(NATS_EXPECTED_LAST_SEQUENCE, expected_last.to_string());
        anyhow::ensure!(
            self.writer.is_none(),
            "a claimed CDC writer must publish an atomic batch"
        );
        // A clustered proposal can pass its sequence check before the
        // previous publish reaches storage. This check runs at apply time.
        if let Some(previous_id) = previous_id {
            headers.insert(NATS_EXPECTED_LAST_MESSAGE_ID, previous_id);
        }
        self.js
            .publish_with_headers(subject.to_owned(), headers, payload.clone())
            .await
            .context("publish")
    }

    async fn settle(&self, ack: Self::Ack) -> anyhow::Result<Published> {
        let ack = ack.await.context("ack")?;
        Ok(Published {
            sequence: ack.sequence,
            duplicate: ack.duplicate,
        })
    }
}

fn has_error_code(error: &anyhow::Error, code: jetstream::ErrorCode) -> bool {
    error.chain().any(|source| {
        source
            .downcast_ref::<jetstream::Error>()
            .is_some_and(|error| error.error_code() == code)
    })
}

// HPUB counts the protocol header block as part of max_payload.
fn header_size(stream: &str, id: &str, expected_last: u64, previous_id: Option<&str>) -> usize {
    let headers = b"NATS/1.0\r\n\r\n".len()
        + AsRef::<str>::as_ref(&NATS_MESSAGE_ID).len()
        + AsRef::<str>::as_ref(&NATS_EXPECTED_STREAM).len()
        + AsRef::<str>::as_ref(&NATS_EXPECTED_LAST_SEQUENCE).len()
        + 3 * b": \r\n".len()
        + expected_last.checked_ilog10().unwrap_or(0) as usize
        + 1
        + id.len()
        + stream.len();
    let previous_header = previous_id.map_or(0, |id| {
        AsRef::<str>::as_ref(&NATS_EXPECTED_LAST_MESSAGE_ID).len() + b": \r\n".len() + id.len()
    });
    headers + previous_header
}

#[cfg(test)]
mod tests {
    use super::header_size;

    #[test]
    fn payload_budget_includes_the_decimal_sequence_and_optional_predecessor() {
        let small = b"NATS/1.0\r\nNats-Msg-Id: id\r\nNats-Expected-Stream: CDC\r\nNats-Expected-Last-Sequence: 0\r\n\r\n";
        assert_eq!(header_size("CDC", "id", 0, None), small.len());
        let large = b"NATS/1.0\r\nNats-Msg-Id: id\r\nNats-Expected-Stream: CDC\r\nNats-Expected-Last-Sequence: 18446744073709551615\r\nNats-Expected-Last-Msg-Id: previous\r\n\r\n";
        assert_eq!(
            header_size("CDC", "id", u64::MAX, Some("previous")),
            large.len()
        );
    }
}
