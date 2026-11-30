//! Read a guest byte stream into a size-limited [`Intake`].
//!
//! The host writes the body after the drain returns, subject to the bucket
//! and prefix restriction. The drain returns an error if the body exceeds the
//! limit or if the collector drops its result channel without reporting.
//! Cancellation of the host call before the drain returns prevents the write.
//!
//! The stream carries no expected length. If the guest ends it early, the host
//! accepts the bytes that arrived within the limit.

use wash_runtime::wasmtime::component::{
    Accessor, HasData, Source, StreamConsumer, StreamReader, StreamResult,
};

use wamn_blobstore::intake::{Intake, IntakeError};

/// Drain `stream` into an [`Intake`] under `limit`, returning the body only on
/// a clean end-of-stream.
///
/// # Errors
///
/// [`IntakeError::TooLarge`] when the body crosses the ceiling, naming the
/// limit and what was observed; [`IntakeError::Incomplete`] when the collector
/// was abandoned without reporting.
pub async fn drain_body<T, D>(
    accessor: &Accessor<T, D>,
    stream: StreamReader<u8>,
    limit: usize,
) -> wash_runtime::wasmtime::Result<Result<Vec<u8>, IntakeError>>
where
    T: 'static,
    D: HasData,
{
    let (done, finished) = tokio::sync::oneshot::channel::<Result<Vec<u8>, IntakeError>>();
    accessor.with(|mut access| {
        stream.pipe(
            &mut access,
            IntakeConsumer {
                intake: Intake::with_limit(limit),
                done: Some(done),
            },
        )
    })?;
    // A collector that vanished without sending is NOT an empty body. Reading
    // it as one is exactly how a zero-length object would overwrite a good one.
    //
    // The refusal says the observed count is UNKNOWN rather than reporting the
    // 0 an empty placeholder would carry: the bytes went with the collector,
    // and a confident "0 bytes" here would be a second, quieter lie about the
    // same event.
    Ok(finished.await.unwrap_or_else(|_| {
        Err(Intake::with_limit(limit)
            .abort("stream collector was dropped without reporting; bytes received is unknown"))
    }))
}

/// Accumulates a body into an [`Intake`], releasing it only at end-of-stream.
struct IntakeConsumer {
    intake: Intake,
    done: Option<tokio::sync::oneshot::Sender<Result<Vec<u8>, IntakeError>>>,
}

impl Drop for IntakeConsumer {
    /// End-of-stream is observed here: the runtime drops the consumer when the
    /// stream ends. Reaching this with `done` still held means no error was
    /// reported along the way, so the body is complete as far as the transport
    /// can tell, and only then is it committed.
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let intake = std::mem::replace(&mut self.intake, Intake::with_limit(0));
            let _ = done.send(Ok(intake.commit()));
        }
    }
}

impl<D> StreamConsumer<D> for IntakeConsumer {
    type Item = u8;

    fn poll_consume(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        store: wash_runtime::wasmtime::StoreContextMut<D>,
        source: Source<Self::Item>,
        finish: bool,
    ) -> std::task::Poll<wash_runtime::wasmtime::Result<StreamResult>> {
        let this = self.get_mut();
        let mut source = source.as_direct(store);
        let bytes = source.remaining();
        if bytes.is_empty() {
            // Nothing offered. An in-memory sink is always ready to accept;
            // the real end-of-stream arrives via `Drop`.
            return std::task::Poll::Ready(Ok(if finish {
                StreamResult::Cancelled
            } else {
                StreamResult::Completed
            }));
        }
        let count = bytes.len();
        if let Err(error) = this.intake.push(bytes) {
            // Report the ceiling HERE rather than through `Drop`, so the caller
            // sees the refusal instead of a body that merely looks short.
            // `Dropped` is wasmtime's disposition for a consumer that will
            // accept no more and reports its error by other means.
            if let Some(done) = this.done.take() {
                let _ = done.send(Err(error));
            }
            return std::task::Poll::Ready(Ok(StreamResult::Dropped));
        }
        source.mark_read(count);
        std::task::Poll::Ready(Ok(StreamResult::Completed))
    }
}
