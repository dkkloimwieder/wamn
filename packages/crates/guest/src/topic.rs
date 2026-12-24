//! Messages for the topic handlers of the project.

#[expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen emits Vec::from_raw_parts with equal length and capacity"
)]
mod bindings {
    wit_bindgen::generate!({
        inline: "package wamn:guest; world topics { import wamn:topic/publisher@0.1.0; }",
        path: "../../../wit/wamn-topic",
        generate_all,
    });
}

use bindings::wamn::topic::publisher as host;

pub use host::PublishError;

/// Publish one message under its full name, `<package>.<topic>`.
///
/// In an operation with a transaction, the host sends the message after the commit.
/// In another operation, the host sends it now and waits for the acknowledgement.
///
/// # Errors
///
/// Returns the reason why the host refused the message. After `Unavailable`, an
/// operation without a transaction does not know if the message arrived.
pub async fn publish(
    topic: impl Into<String>,
    body: impl Into<String>,
) -> Result<(), PublishError> {
    host::publish(topic.into(), body.into()).await
}
