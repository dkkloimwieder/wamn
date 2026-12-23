//! Raw bytes for devices beside the edge.

use std::fs::File;
use std::io::{self, Read, Write};
use std::time::Duration;

use rustix::termios::{QueueSelector, tcdrain, tcflush};
use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest, unix::AsyncFd};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout_at};

use wash_runtime::engine::ctx::{ActiveCtx, SharedCtx};
use wash_runtime::wasmtime::{Result, component::Accessor};

use crate::config::{SerialConfig, TcpConfig};
use crate::connection::{MAX_BODY_BYTES, bounded, direct_deadline, invocation};

mod bindings {
    wash_runtime::wasmtime::component::bindgen!({
        path: "../../wit/wamn-device",
        inline: "package wamn:edge; world edge-device { import wamn:device/bytes@0.1.0; }",
        imports: { default: async | trappable },
        wasmtime_crate: wash_runtime::wasmtime,
    });
}

pub(crate) use bindings::wamn::device::bytes::add_to_linker;
use bindings::wamn::device::bytes::{self, DeviceError};

impl bytes::Host for ActiveCtx<'_> {}

impl<T: Send + 'static> bytes::HostWithStore<T> for SharedCtx {
    async fn write(
        accessor: &Accessor<T, Self>,
        requirement: String,
        data: Vec<u8>,
    ) -> Result<Result<(), DeviceError>> {
        Ok(call(accessor, requirement, &data, false).await?.map(|_| ()))
    }

    async fn ask(
        accessor: &Accessor<T, Self>,
        requirement: String,
        data: Vec<u8>,
    ) -> Result<Result<Vec<u8>, DeviceError>> {
        call(accessor, requirement, &data, true).await
    }
}

async fn call<T: Send + 'static>(
    accessor: &Accessor<T, SharedCtx>,
    requirement: String,
    data: &[u8],
    ask: bool,
) -> Result<Result<Vec<u8>, DeviceError>> {
    let (component, execution, writes) = invocation(accessor)?;
    let result = match (execution, component.devices.get(&requirement)) {
        (None, _) => Err(Failure::transport(anyhow::anyhow!(
            "missing execution scope"
        ))),
        (_, None) => Err(Failure::new(DeviceError::Unbound)),
        (Some(execution), Some(device)) => execution
            .run(device.exchange(&writes, data, ask, direct_deadline(&execution)))
            .await
            .unwrap_or_else(|| Err(Failure::new(DeviceError::Timeout))),
    };
    Ok(result.map_err(|failure| {
        let reason = match failure.source {
            Some(source) => format!("{source:#}"),
            None => format!("{:?}", failure.error),
        };
        tracing::warn!(connection = %bounded(requirement), reason = %bounded(reason), "device call failed");
        failure.error
    }))
}

#[derive(Debug)]
struct Failure {
    error: DeviceError,
    source: Option<anyhow::Error>,
}

impl Failure {
    fn new(error: DeviceError) -> Self {
        Self {
            error,
            source: None,
        }
    }

    fn transport(cause: anyhow::Error) -> Self {
        Self {
            error: DeviceError::Transport("device communication failed".into()),
            source: Some(cause),
        }
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::transport(error.into())
    }
}

#[derive(Debug)]
pub(crate) enum Device {
    Tcp(TcpConfig),
    Serial {
        config: SerialConfig,
        port: Mutex<Option<AsyncFd<File>>>,
    },
}

impl Device {
    pub(crate) fn serial(config: SerialConfig) -> Self {
        Self::Serial {
            config,
            port: Mutex::new(None),
        }
    }

    async fn exchange(
        &self,
        writes: &crate::writes::Writes,
        data: &[u8],
        ask: bool,
        deadline: Instant,
    ) -> Result<Vec<u8>, Failure> {
        if data.len() > MAX_BODY_BYTES {
            return Err(Failure::new(DeviceError::TooLarge));
        }
        check_time(deadline)?;
        timeout_at(deadline, async {
            match self {
                Self::Tcp(config) => {
                    let mut stream = TcpStream::connect(&config.address).await?;
                    send(writes, Stream::Tcp(&mut stream), data, deadline).await?;
                    // Closing with unread status can reset the connection and lose queued output.
                    let mut status = [0; 4096];
                    if ask {
                        let answer =
                            line(Stream::Tcp(&mut stream), config.max_frame, deadline).await?;
                        if let Ok(mut socket) = stream.into_std() {
                            while Instant::now() < deadline
                                && matches!(socket.read(&mut status), Ok(n) if n > 0)
                            {
                            }
                        }
                        return Ok(answer);
                    }
                    stream.shutdown().await?;
                    let end = deadline.min(Instant::now() + Duration::from_secs(1));
                    while Instant::now() < end {
                        match timeout_at(end, stream.read(&mut status)).await {
                            Ok(Ok(0)) | Err(_) => break,
                            Ok(Ok(_)) => (),
                            Ok(Err(error)) => return Err(error.into()),
                        }
                    }
                    Ok(Vec::new())
                }
                Self::Serial { config, port } => {
                    let mut idle = port.lock().await;
                    check_time(deadline)?;
                    let fd = match idle.take() {
                        Some(fd) => fd,
                        None => register(
                            crate::serial::open_raw(config, rustix::fs::OFlags::RDWR)
                                .map_err(Failure::transport)?,
                        )?,
                    };
                    let mut active = SerialCall(Some(fd));
                    let fd = active.0.as_ref().expect("the call owns the port");
                    tcflush(fd.get_ref(), QueueSelector::IFlush).map_err(io::Error::from)?;
                    send(writes, Stream::Serial(fd), data, deadline).await?;
                    // A later cancellation must not flush output from a successful call.
                    let port = fd.get_ref().try_clone()?;
                    tokio::task::spawn_blocking(move || tcdrain(port))
                        .await
                        .map_err(|error| Failure::transport(error.into()))?
                        .map_err(io::Error::from)?;
                    check_time(deadline)?;
                    let answer = if ask {
                        line(Stream::Serial(fd), config.max_frame, deadline).await?
                    } else {
                        Vec::new()
                    };
                    *idle = active.0.take();
                    Ok(answer)
                }
            }
        })
        .await
        .map_err(|_| Failure::new(DeviceError::Timeout))?
    }
}

// Only a successful call returns the port to the mutex. Cancel queued I/O before closing.
struct SerialCall(Option<AsyncFd<File>>);

impl Drop for SerialCall {
    fn drop(&mut self) {
        if let Some(port) = &self.0 {
            let _ = tcflush(port.get_ref(), QueueSelector::IOFlush);
        }
    }
}

fn check_time(deadline: Instant) -> Result<(), Failure> {
    if Instant::now() >= deadline {
        return Err(Failure::new(DeviceError::Timeout));
    }
    Ok(())
}

fn write(
    writes: &crate::writes::Writes,
    attempt: impl FnOnce() -> io::Result<usize>,
) -> io::Result<usize> {
    writes.begin()?;
    let result = attempt();
    if matches!(result, Ok(0) | Err(_)) {
        writes.unsent();
    }
    result
}

/// Submit all bytes to the kernel before the deadline.
async fn send(
    writes: &crate::writes::Writes,
    mut stream: Stream<'_>,
    mut data: &[u8],
    deadline: Instant,
) -> Result<(), Failure> {
    while !data.is_empty() {
        let written = match &mut stream {
            Stream::Tcp(socket) => {
                socket.writable().await?;
                check_time(deadline)?;
                match write(writes, || socket.try_write(data)) {
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                    result => result?,
                }
            }
            Stream::Serial(fd) => {
                let mut ready = fd.writable().await?;
                check_time(deadline)?;
                let Ok(result) = ready.try_io(|port| write(writes, || port.get_ref().write(data)))
                else {
                    continue;
                };
                result?
            }
        };
        if written == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero).into());
        }
        data = &data[written..];
    }
    Ok(())
}

#[expect(
    deprecated,
    reason = "File keeps its descriptor open and unchanged as required by AsyncFd::register"
)]
fn register(file: File) -> io::Result<AsyncFd<File>> {
    AsyncFd::new(file)
}

enum Stream<'a> {
    Tcp(&'a mut TcpStream),
    Serial(&'a AsyncFd<File>),
}

async fn line(mut input: Stream<'_>, limit: usize, deadline: Instant) -> Result<Vec<u8>, Failure> {
    let mut answer = Vec::new();
    let mut buffer = [0; 1024];
    loop {
        check_time(deadline)?;
        let count = match &mut input {
            Stream::Tcp(stream) => stream.read(&mut buffer).await?,
            Stream::Serial(fd) => {
                fd.async_io(Interest::READABLE, |mut file| file.read(&mut buffer))
                    .await?
            }
        };
        check_time(deadline)?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        for &byte in &buffer[..count] {
            if byte == b'\n' {
                if answer.last() == Some(&b'\r') {
                    answer.pop();
                }
                return Ok(answer);
            }
            if answer.len() == limit {
                return Err(Failure::new(DeviceError::TooLarge));
            }
            answer.push(byte);
        }
    }
}

#[cfg(test)]
mod tests;
