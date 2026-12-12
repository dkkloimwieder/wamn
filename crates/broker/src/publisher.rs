//! JetStream publishing for the change reader.

use anyhow::Context as _;
use async_nats::header::{HeaderMap, NATS_MESSAGE_ID};
use async_nats::jetstream;
use async_nats::jetstream::context::{PublishError, PublishErrorKind};
use bytes::Bytes;
use wamn_event::reader::{EventPublisher, Published};

/// Publish captured rows to JetStream.
#[derive(Debug)]
pub struct JetStreamPublisher {
    js: jetstream::Context,
    max_payload: usize,
}

impl JetStreamPublisher {
    pub fn new(client: async_nats::Client) -> Self {
        let max_payload = client.max_payload();
        Self {
            js: jetstream::new(client),
            max_payload,
        }
    }
}

impl EventPublisher for JetStreamPublisher {
    fn payload_limit(&self, id: &str) -> usize {
        self.max_payload.saturating_sub(header_size(id))
    }

    fn is_payload_error(&self, error: &anyhow::Error) -> bool {
        error.chain().any(|source| {
            source
                .downcast_ref::<PublishError>()
                .is_some_and(|error| error.kind() == PublishErrorKind::MaxPayloadExceeded)
        }) || has_error_code(error, jetstream::ErrorCode::STREAM_MESSAGE_EXCEEDS_MAXIMUM)
    }

    async fn publish(&self, subject: &str, id: &str, payload: &Bytes) -> anyhow::Result<Published> {
        let mut headers = HeaderMap::new();
        headers.insert(NATS_MESSAGE_ID, id);
        let ack = self
            .js
            .publish_with_headers(subject.to_owned(), headers, payload.clone())
            .await
            .context("publish")?
            .await
            .context("ack")?;
        Ok(Published {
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
fn header_size(id: &str) -> usize {
    b"NATS/1.0\r\n\r\n".len()
        + AsRef::<str>::as_ref(&NATS_MESSAGE_ID).len()
        + b": \r\n".len()
        + id.len()
}

#[cfg(test)]
mod tests {
    #[test]
    fn payload_budget_reserves_only_the_message_id_header() {
        assert_eq!(
            super::header_size("id"),
            b"NATS/1.0\r\nNats-Msg-Id: id\r\n\r\n".len()
        );
    }
}
