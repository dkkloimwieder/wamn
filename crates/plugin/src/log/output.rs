//! Guest standard output uses the workload binding for the life of each stream.
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::io::AsyncWrite;
use wamn_log_event::MESSAGE_LIMIT;
use wash_runtime::wasmtime::{self, AsContextMut as _, component::Access};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdoutStream, WasiCli, WasiCliView};
use wasmtime_wasi::p2::{DynOutputStream, OutputStream, Pollable, StreamResult};
use wasmtime_wasi::p3::bindings::cli::{stderr, stdout};

use super::{
    ID, LogContext, Logger, Map, Origin, Severity, SharedCtx, WitInterface, WitWorld, WorkloadItem,
};

const OUTPUTS: [(&str, &str, &str, bool); 2] = [
    (
        "wasi:cli/stdout@0.2.0",
        "get-stdout",
        "wasi:cli/stdout@0.3.0",
        false,
    ),
    (
        "wasi:cli/stderr@0.2.0",
        "get-stderr",
        "wasi:cli/stderr@0.3.0",
        true,
    ),
];

pub(super) fn interfaces() -> WitWorld {
    WitWorld {
        imports: OUTPUTS
            .into_iter()
            .flat_map(|(p2, _, p3, _)| [p2, p3])
            .map(WitInterface::from)
            .collect(),
        ..Default::default()
    }
}

pub(super) fn bind(item: &mut WorkloadItem<'_>) -> anyhow::Result<()> {
    // ActiveScope replaces the store's component ID during each invocation.
    let component: Arc<str> = Arc::from(item.id());
    for (p2, get, p3, error) in OUTPUTS {
        let p2_component = Arc::clone(&component);
        let p3_component = Arc::clone(&component);
        item.wasi_override_instance(p2)?
            .func_wrap(get, move |mut store, ()| {
                let ctx = store.data_mut();
                let stream = Output::new(ctx, &p2_component, error)?.p2_stream();
                Ok((ctx.table.push(stream)?,))
            })?;
        item.wasi_override_instance(p3)?.func_wrap(
            "write-via-stream",
            move |mut store, (data,)| {
                let output = Output::new(store.data(), &p3_component, error)?;
                let mut builder = WasiCtx::builder();
                if error {
                    builder.stderr(output);
                } else {
                    builder.stdout(output);
                }
                // WASI takes ownership of the writer synchronously. Restore the
                // guest's other CLI settings before returning its completion future.
                let mut ctx = builder.build();
                std::mem::swap(ctx.cli(), store.data_mut().cli().ctx);
                let access = Access::<_, WasiCli>::new(store.as_context_mut(), SharedCtx::cli);
                let result = if error {
                    <WasiCli as stderr::HostWithStore<_>>::write_via_stream(access, data)
                } else {
                    <WasiCli as stdout::HostWithStore<_>>::write_via_stream(access, data)
                };
                std::mem::swap(ctx.cli(), store.data_mut().cli().ctx);
                Ok((result?,))
            },
        )?;
    }
    Ok(())
}

struct Output {
    logger: Arc<Logger>,
    component: Arc<str>,
    workload: Arc<str>,
    error: bool,
}

impl Output {
    fn new(ctx: &SharedCtx, component: &Arc<str>, error: bool) -> wasmtime::Result<Self> {
        let ctx = &ctx.active_ctx;
        Ok(Self {
            logger: ctx.try_get_plugin(ID)?,
            component: Arc::clone(component),
            workload: Arc::clone(&ctx.workload_id),
            error,
        })
    }

    fn stream(&self) -> Lines {
        Lines {
            output: Self {
                logger: Arc::clone(&self.logger),
                component: Arc::clone(&self.component),
                workload: Arc::clone(&self.workload),
                error: self.error,
            },
            pending: Vec::new(),
            truncated: false,
        }
    }
}

impl IsTerminal for Output {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for Output {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(self.stream())
    }

    // Accept bytes synchronously so dropping a store cannot cancel queued writes.
    fn p2_stream(&self) -> DynOutputStream {
        Box::new(self.stream())
    }
}

struct Lines {
    output: Output,
    pending: Vec<u8>,
    truncated: bool,
}

impl Lines {
    fn append(&mut self, bytes: &[u8]) {
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            let text = part.strip_suffix(b"\n");
            let mut bytes = text.unwrap_or(part);
            while !bytes.is_empty() {
                let take = bytes.len().min(MESSAGE_LIMIT - self.pending.len());
                self.pending.extend_from_slice(&bytes[..take]);
                bytes = &bytes[take..];
                if !bytes.is_empty() {
                    self.truncated = true;
                    self.send(complete_prefix(&self.pending));
                }
            }
            if text.is_some() {
                self.send(self.pending.len());
                self.truncated = false;
            }
        }
    }

    fn finish(&mut self) {
        if !self.pending.is_empty() {
            self.send(self.pending.len());
        }
    }

    fn send(&mut self, end: usize) {
        // Replacement characters can expand invalid input beyond the byte limit.
        let message = String::from_utf8_lossy(&self.pending[..end]);
        let mut rest = message.as_ref();
        while rest.len() > MESSAGE_LIMIT {
            let (piece, tail) = rest.split_at(rest.floor_char_boundary(MESSAGE_LIMIT));
            self.write_piece(piece, true);
            self.truncated = true;
            rest = tail;
        }
        self.write_piece(rest, self.truncated);
        self.pending.drain(..end);
    }

    fn write_piece(&self, message: &str, message_cut: bool) {
        let (origin, severity) = if self.output.error {
            (Origin::Stderr, Severity::Error)
        } else {
            (Origin::Stdout, Severity::Info)
        };
        self.output.logger.write(
            &self.output.component,
            LogContext {
                workload: Some(&self.output.workload),
                origin,
                message_cut,
                ..Default::default()
            },
            severity,
            message,
            &Map::new(),
        );
    }
}

// Keep only an incomplete trailing sequence for the next write.
fn complete_prefix(bytes: &[u8]) -> usize {
    let mut rest = bytes;
    while let Err(error) = str::from_utf8(rest) {
        rest = &rest[error.valid_up_to()..];
        let Some(len) = error.error_len() else {
            return bytes.len() - rest.len();
        };
        rest = &rest[len..];
    }
    bytes.len()
}

impl Drop for Lines {
    fn drop(&mut self) {
        self.finish();
    }
}

#[async_trait::async_trait]
impl Pollable for Lines {
    async fn ready(&mut self) {}
}

impl OutputStream for Lines {
    fn check_write(&mut self) -> StreamResult<usize> {
        Ok(MESSAGE_LIMIT)
    }
    fn write(&mut self, bytes: bytes::Bytes) -> StreamResult<()> {
        self.append(&bytes);
        Ok(())
    }
    fn flush(&mut self) -> StreamResult<()> {
        Ok(())
    }
}

impl AsyncWrite for Lines {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.append(data);
        Poll::Ready(Ok(data.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.finish();
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests;
