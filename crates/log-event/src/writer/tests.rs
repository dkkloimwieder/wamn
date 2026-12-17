use std::io;
use std::sync::mpsc::{Receiver, Sender, channel};

use super::*;

const WATCHDOG: Duration = Duration::from_secs(10);

struct Writer {
    started: Sender<Vec<u8>>,
    resume: Receiver<io::Result<()>>,
}

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.started.send(bytes.to_vec()).unwrap();
        self.resume.recv_timeout(WATCHDOG).unwrap()?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn paused(limit: usize) -> (Queue, Receiver<Vec<u8>>, Sender<io::Result<()>>) {
    let (started, writes) = channel();
    let (resume, commands) = channel();
    let queue = Queue::start(
        "test",
        limit,
        Writer {
            started,
            resume: commands,
        },
    );
    (queue, writes, resume)
}

fn assert_report(bytes: &[u8], count: u64) {
    let event: Value = serde_json::from_slice(bytes.strip_suffix(b"\n").unwrap()).unwrap();
    assert_eq!(event["service"], "test");
    assert_eq!(event["severity"], "warn");
    assert_eq!(event["audience"], "platform");
    assert_eq!(event["origin"], "native");
    assert_eq!(event["message"], "log events dropped");
    let fields: Value = serde_json::from_str(event["fields_json"].as_str().unwrap()).unwrap();
    assert_eq!(fields, json!({"dropped": count}));
}

#[test]
fn stalled_writes_count_capacity_and_preserve_order() {
    let (queue, writes, resume) = paused(12);
    let mut first = Vec::with_capacity(8);
    first.push(1);
    queue.send(first);
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [1]);
    queue.send(vec![2; 5]);
    queue.send(vec![3; 3]);
    queue.send(vec![4; 2]);
    queue.send(vec![5]);
    resume.send(Ok(())).unwrap();
    assert_report(&writes.recv_timeout(WATCHDOG).unwrap(), 2);
    resume.send(Ok(())).unwrap();
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [3; 3]);
    resume.send(Ok(())).unwrap();
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [5]);
    resume.send(Ok(())).unwrap();
    assert!(queue.flush(WATCHDOG));
}

#[test]
fn drops_during_a_report_follow_the_next_line() {
    let (queue, writes, resume) = paused(1);
    queue.send(vec![1]);
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [1]);
    queue.send(vec![2]);
    resume.send(Ok(())).unwrap();
    assert_report(&writes.recv_timeout(WATCHDOG).unwrap(), 1);
    assert!(!queue.flush(Duration::ZERO));
    queue.send(vec![3]);
    queue.send(vec![4]);
    queue.send(vec![5]);
    resume.send(Ok(())).unwrap();
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [3]);
    resume.send(Ok(())).unwrap();
    assert_report(&writes.recv_timeout(WATCHDOG).unwrap(), 2);
    resume.send(Ok(())).unwrap();
    assert!(queue.flush(WATCHDOG));
}

#[test]
fn failed_line_defers_the_drop_report() {
    let (queue, writes, resume) = paused(2);
    queue.send(vec![1]);
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [1]);
    queue.send(vec![2]);
    queue.send(vec![3]);
    queue.send(vec![4]);
    resume.send(Err(io::ErrorKind::BrokenPipe.into())).unwrap();
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [2]);
    resume.send(Ok(())).unwrap();
    assert_report(&writes.recv_timeout(WATCHDOG).unwrap(), 2);
    resume.send(Ok(())).unwrap();
    assert!(queue.flush(WATCHDOG));
}

#[test]
fn failed_report_preserves_old_and_new_drops() {
    let (queue, writes, resume) = paused(1);
    queue.send(vec![1]);
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [1]);
    queue.send(vec![2]);
    resume.send(Ok(())).unwrap();
    assert_report(&writes.recv_timeout(WATCHDOG).unwrap(), 1);
    queue.send(vec![3]);
    queue.send(vec![4]);
    queue.send(vec![5]);
    resume.send(Err(io::ErrorKind::BrokenPipe.into())).unwrap();
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [3]);
    resume.send(Ok(())).unwrap();
    assert_report(&writes.recv_timeout(WATCHDOG).unwrap(), 3);
    resume.send(Ok(())).unwrap();
    assert!(queue.flush(WATCHDOG));
}

#[test]
fn flush_includes_the_last_write() {
    let (queue, writes, resume) = paused(1);
    assert!(queue.flush(Duration::ZERO));
    queue.send(vec![1]);
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [1]);
    assert!(!queue.flush(Duration::ZERO));
    resume.send(Ok(())).unwrap();
    assert!(queue.flush(WATCHDOG));
}

#[test]
fn an_oversized_line_leaves_a_report_pending() {
    let (queue, writes, resume) = paused(1);
    queue.send(vec![1; 2]);
    assert!(!queue.flush(Duration::ZERO));
    queue.send(vec![2]);
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [2]);
    resume.send(Ok(())).unwrap();
    assert_report(&writes.recv_timeout(WATCHDOG).unwrap(), 1);
    resume.send(Ok(())).unwrap();
    assert!(queue.flush(WATCHDOG));
}

#[test]
fn write_error_loses_only_one_line() {
    let (queue, writes, resume) = paused(2);
    queue.send(vec![1]);
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [1]);
    queue.send(vec![2]);
    resume.send(Ok(())).unwrap();
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [2]);
    resume.send(Err(io::ErrorKind::BrokenPipe.into())).unwrap();
    queue.send(vec![3]);
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [3]);
    resume.send(Ok(())).unwrap();
    assert!(queue.flush(WATCHDOG));
    assert_eq!(writes.try_recv(), Err(mpsc::TryRecvError::Empty));
}

#[test]
fn interrupted_write_retries_the_whole_line_once() {
    let (queue, writes, resume) = paused(3);
    queue.send(b"ab\n".to_vec());
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), b"ab\n");
    resume.send(Err(io::ErrorKind::Interrupted.into())).unwrap();
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), b"ab\n");
    resume.send(Ok(())).unwrap();
    assert!(queue.flush(WATCHDOG));
    assert_eq!(writes.try_recv(), Err(mpsc::TryRecvError::Empty));
}

#[test]
fn flush_times_out_while_a_write_is_stalled() {
    let (queue, writes, resume) = paused(1);
    queue.send(vec![1]);
    assert_eq!(writes.recv_timeout(WATCHDOG).unwrap(), [1]);
    let (finished, result) = channel();
    std::thread::spawn(move || {
        let flushed = queue.flush(Duration::from_millis(100));
        finished.send((queue, flushed)).unwrap();
    });
    let (queue, flushed) = result.recv_timeout(WATCHDOG).unwrap();
    assert!(!flushed);
    resume.send(Ok(())).unwrap();
    assert!(queue.flush(WATCHDOG));
}
