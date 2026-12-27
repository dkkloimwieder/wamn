//! The serial source of the device loop: the host owns the port.
//!
//! The host opens the tty read-only, sets raw mode and the baud rate, and
//! reads frames that end in a newline. It drops a trailing carriage return. It
//! drops an empty frame, a frame that is not UTF-8, and a frame longer than
//! `max_frame`, because these show a misconfigured device. The reader never
//! waits for the device loop. Frames wait in a bounded queue, and the reader
//! drops a new frame while the queue is full. It counts each dropped frame. It
//! logs the first invalid frame and the first frame that a full queue drops.
//! The device operation receives the frame as text.

use std::fs::File;
use std::io::Read;
use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Context as _;
use chrono::{DateTime, Utc};
use rustix::fs::{Mode, OFlags};
use rustix::termios::{ControlModes, OptionalActions, SpecialCodeIndex};
use tokio::sync::mpsc::{self, error::TrySendError};

use crate::config::SerialConfig;

/// How long one read waits for a byte, in tenths of a second, before the
/// reader looks whether the loop still wants frames.
const READ_WAIT_DECISECONDS: u8 = 1;

/// The text of one frame, and the time when the reader read its newline.
#[derive(Debug)]
pub struct CapturedFrame {
    pub text: String,
    pub captured_at: DateTime<Utc>,
}

/// The frames of an open serial port, and the count of frames it dropped.
#[derive(Debug)]
pub struct SerialFrames {
    pub frames: mpsc::Receiver<CapturedFrame>,
    pub dropped: Arc<AtomicU64>,
}

/// Open the port of `config` and read its frames on a thread. The thread ends
/// when the receiver closes or the port fails.
///
/// At most `max_waiting_frames` frames wait for the receiver.
pub fn open(config: &SerialConfig, max_waiting_frames: NonZeroU16) -> anyhow::Result<SerialFrames> {
    let port = open_raw(config, OFlags::RDONLY)
        .with_context(|| format!("open the serial port {}", config.path.display()))?;
    rustix::fs::fcntl_setfl(&port, OFlags::empty()).context("clear the non-blocking flag")?;
    let (frames, received) = mpsc::channel(usize::from(max_waiting_frames.get()));
    let dropped = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&dropped);
    let max_frame = config.max_frame;
    std::thread::Builder::new()
        .name("wamn-edge-serial".to_owned())
        .spawn(move || read_frames(port, max_frame, &frames, &counter))
        .context("start the serial reader")?;
    Ok(SerialFrames {
        frames: received,
        dropped,
    })
}

/// Open without waiting for carrier. Only the frame reader switches to blocking reads.
pub(crate) fn open_raw(config: &SerialConfig, access: OFlags) -> anyhow::Result<File> {
    let port = rustix::fs::open(
        &config.path,
        access | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut termios = rustix::termios::tcgetattr(&port).context("read the tty mode")?;
    termios.make_raw();
    termios.control_modes |= ControlModes::CLOCAL | ControlModes::CREAD;
    termios
        .set_speed(config.baud)
        .with_context(|| format!("set the baud rate {}", config.baud))?;
    let reader = access == OFlags::RDONLY;
    termios.special_codes[SpecialCodeIndex::VMIN] = u8::from(!reader);
    termios.special_codes[SpecialCodeIndex::VTIME] = if reader { READ_WAIT_DECISECONDS } else { 0 };
    rustix::termios::tcsetattr(&port, OptionalActions::Now, &termios)
        .context("set the tty mode")?;
    Ok(File::from(port))
}

/// Send each frame of `port` to `frames` until the receiver closes or a read
/// fails, and count each dropped frame in `dropped`. It never waits for the
/// receiver. A read that returns no byte is a read wait that ended.
fn read_frames(
    mut port: impl Read,
    max_frame: usize,
    frames: &mpsc::Sender<CapturedFrame>,
    dropped: &AtomicU64,
) {
    let mut frame = Vec::with_capacity(max_frame);
    let mut too_long = false;
    let mut invalid_logged = false;
    let mut full_logged = false;
    let mut buffer = [0; 256];
    while !frames.is_closed() {
        let read = match port.read(&mut buffer) {
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                tracing::warn!(%error, "the serial port failed; the device loop ends");
                return;
            }
        };
        for &byte in &buffer[..read] {
            if byte != b'\n' {
                if frame.len() == max_frame {
                    too_long = true;
                } else if !too_long {
                    frame.push(byte);
                }
                continue;
            }
            let text = if too_long {
                Err("longer than max_frame")
            } else {
                frame_text(&frame)
            };
            match text {
                Ok(text) => match frames.try_send(CapturedFrame {
                    text,
                    captured_at: Utc::now(),
                }) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        drop_frame(dropped, &mut full_logged, "the queue is full");
                    }
                    Err(TrySendError::Closed(_)) => return,
                },
                Err(reason) => drop_frame(dropped, &mut invalid_logged, reason),
            }
            frame.clear();
            too_long = false;
        }
    }
}

/// The text of one frame without its carriage return, or why it is dropped.
fn frame_text(frame: &[u8]) -> Result<String, &'static str> {
    let frame = frame.strip_suffix(b"\r").unwrap_or(frame);
    if frame.is_empty() {
        return Err("empty");
    }
    std::str::from_utf8(frame)
        .map(str::to_owned)
        .map_err(|_| "not UTF-8")
}

/// Count one dropped frame, and log it unless `logged` is already true.
fn drop_frame(dropped: &AtomicU64, logged: &mut bool, reason: &'static str) {
    dropped.fetch_add(1, Ordering::Relaxed);
    if !std::mem::replace(logged, true) {
        tracing::warn!(
            reason,
            "the edge drops a device frame; it counts each drop and does not log each one"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::sync::atomic::{AtomicU64, Ordering};

    use chrono::{DateTime, Utc};
    use tokio::sync::mpsc;

    use super::read_frames;

    /// A port that returns its reads in order, then fails.
    struct Port(Vec<&'static [u8]>);

    impl Read for Port {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            let chunk = self.0.remove(0);
            buffer[..chunk.len()].copy_from_slice(chunk);
            Ok(chunk.len())
        }
    }

    #[test]
    fn frames_split_on_newlines_and_a_long_or_empty_frame_is_dropped() {
        let (sender, mut receiver) = mpsc::channel(8);
        let port = Port(vec![
            b"12.5 k",
            b"g\r\n\n",
            b"",
            b"0123456789ABC\nshort\n",
            b"\xff\n7\n",
        ]);
        let dropped = AtomicU64::new(0);
        read_frames(port, 8, &sender, &dropped);
        drop(sender);
        let mut frames = Vec::new();
        while let Some(frame) = receiver.blocking_recv() {
            frames.push(frame.text);
        }
        assert_eq!(frames, ["12.5 kg", "short", "7"]);
        assert_eq!(
            dropped.load(Ordering::Relaxed),
            3,
            "the empty, long and non-UTF-8 frames"
        );
    }

    /// A port that notes when each read starts.
    struct TimedPort {
        port: Port,
        reads: Vec<DateTime<Utc>>,
    }

    impl Read for TimedPort {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.reads.push(Utc::now());
            self.port.read(buffer)
        }
    }

    /// The loop is in a slow call until the last read, so it takes no frame before that.
    #[test]
    fn frames_that_arrive_during_a_slow_call_keep_their_times_and_order() {
        let (sender, mut receiver) = mpsc::channel(8);
        let mut port = TimedPort {
            port: Port(vec![b"first\n", b"sec", b"ond\n", b"third\n"]),
            reads: Vec::new(),
        };
        read_frames(&mut port, 8, &sender, &AtomicU64::new(0));
        for (text, newline_read) in [("first", 0), ("second", 2), ("third", 3)] {
            let frame = receiver.try_recv().expect("the frame waits in the queue");
            assert_eq!(frame.text, text);
            let arrival = port.reads[newline_read]..=port.reads[newline_read + 1];
            assert!(
                arrival.contains(&frame.captured_at),
                "{text} has the time of its newline"
            );
        }
    }

    #[test]
    fn a_full_queue_drops_and_counts_each_new_frame() {
        let (sender, mut receiver) = mpsc::channel(2);
        let dropped = AtomicU64::new(0);
        read_frames(Port(vec![b"1\n2\n3\n", b"4\n5\n"]), 8, &sender, &dropped);
        let waiting: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok())
            .map(|frame| frame.text)
            .collect();
        assert_eq!(waiting, ["1", "2"]);
        assert_eq!(dropped.load(Ordering::Relaxed), 3);
    }
}
