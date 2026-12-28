//! Limit stalled writes only while serving an updates response over HTTP/1.

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Sleep;

#[derive(Clone)]
pub(super) struct Updates;

#[derive(Default)]
pub(super) struct Connection(AtomicBool);

impl Connection {
    pub(super) fn wrap<T>(&self, io: T) -> Browser<'_, T> {
        Browser {
            io,
            updates: &self.0,
            stalled: None,
        }
    }

    pub(super) fn response<B>(&self, response: &hyper::Response<B>) {
        self.0.store(
            response.extensions().get::<Updates>().is_some(),
            Ordering::Relaxed,
        );
    }
}

pub(super) struct Browser<'a, T> {
    io: T,
    updates: &'a AtomicBool,
    stalled: Option<Pin<Box<Sleep>>>,
}

impl<T> Browser<'_, T> {
    fn progress<R>(
        &mut self,
        cx: &mut Context<'_>,
        result: Poll<io::Result<R>>,
    ) -> Poll<io::Result<R>> {
        if result.is_ready() || !self.updates.load(Ordering::Relaxed) {
            self.stalled = None;
        } else {
            let timer = self
                .stalled
                .get_or_insert_with(|| Box::pin(tokio::time::sleep(Duration::from_secs(30))));
            if timer.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
            }
        }
        result
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Browser<'_, T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Browser<'_, T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.io).poll_write(cx, buf);
        self.progress(cx, result)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.io).poll_write_vectored(cx, bufs);
        self.progress(cx, result)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.io).poll_flush(cx);
        self.progress(cx, result)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
