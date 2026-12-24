//! JetStream publishing for the change reader.

use anyhow::Context as _;
use async_nats::header::{HeaderMap, NATS_MESSAGE_ID};
use async_nats::jetstream;
use async_nats::jetstream::context::{PublishError, PublishErrorKind};
use bytes::Bytes;
use wamn_event::reader::{EventPublisher, Published, TraceHeader};

/// JetStream refuses a larger header block with error 10097.
const MAX_HEADER_BYTES: usize = u16::MAX as usize;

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
    fn payload_limit(&self, id: &str, trace: &[TraceHeader]) -> usize {
        let headers = header_size(id, trace);
        if headers > MAX_HEADER_BYTES {
            return 0;
        }
        self.max_payload.saturating_sub(headers)
    }

    fn is_payload_error(&self, error: &anyhow::Error) -> bool {
        error.chain().any(|source| {
            source
                .downcast_ref::<PublishError>()
                .is_some_and(|error| error.kind() == PublishErrorKind::MaxPayloadExceeded)
        }) || error_code(error) == Some(jetstream::ErrorCode::STREAM_MESSAGE_EXCEEDS_MAXIMUM)
    }

    fn is_capacity_error(&self, error: &anyhow::Error) -> bool {
        capacity_refusal(error)
    }

    async fn publish(
        &self,
        subject: &str,
        id: &str,
        trace: &[TraceHeader],
        payload: &Bytes,
    ) -> anyhow::Result<Published> {
        let mut headers = HeaderMap::new();
        headers.insert(NATS_MESSAGE_ID, id);
        for (name, value) in trace {
            headers.insert(*name, value.as_str());
        }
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

fn error_code(error: &anyhow::Error) -> Option<jetstream::ErrorCode> {
    error.chain().find_map(|source| {
        source
            .downcast_ref::<jetstream::Error>()
            .map(jetstream::Error::error_code)
    })
}

fn capacity_refusal(error: &anyhow::Error) -> bool {
    matches!(
        error_code(error),
        Some(
            jetstream::ErrorCode::STREAM_STORE_FAILED
                | jetstream::ErrorCode::STREAM_LIMITS
                | jetstream::ErrorCode::STORAGE_RESOURCES_EXCEEDED
                | jetstream::ErrorCode::ACCOUNT_RESOURCES_EXCEEDED
        )
    )
}

fn header_size(id: &str, trace: &[TraceHeader]) -> usize {
    let trace = trace.iter().map(|(name, value)| (*name, value.as_str()));
    header_block_size(
        [(AsRef::<str>::as_ref(&NATS_MESSAGE_ID), id)]
            .into_iter()
            .chain(trace),
    )
}

/// The size of the protocol header block. HPUB counts it as part of `max_payload`.
pub fn header_block_size<'a>(headers: impl IntoIterator<Item = (&'a str, &'a str)>) -> usize {
    b"NATS/1.0\r\n\r\n".len()
        + headers
            .into_iter()
            .map(|(name, value)| name.len() + b": \r\n".len() + value.len())
            .sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_capacity_and_oversized_payloads_have_different_dispositions() {
        for (code, wait) in [
            (jetstream::ErrorCode::STREAM_STORE_FAILED, true),
            (jetstream::ErrorCode::STREAM_MESSAGE_EXCEEDS_MAXIMUM, false),
        ] {
            let refusal: jetstream::Error = serde_json::from_value(serde_json::json!({
                "code": 503, "err_code": code
            }))
            .unwrap();
            let error = PublishError::with_source(PublishErrorKind::Other, refusal);
            assert_eq!(
                capacity_refusal(&anyhow::Error::new(error).context("ack")),
                wait
            );
        }
    }

    #[test]
    fn payload_budget_reserves_the_message_id_and_trace_headers() {
        assert_eq!(
            super::header_size("id", &[("traceparent", "parent".into())]),
            b"NATS/1.0\r\nNats-Msg-Id: id\r\ntraceparent: parent\r\n\r\n".len()
        );
    }
}
