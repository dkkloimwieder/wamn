use std::io::Write;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use super::{JsonLayer, Severity, Value, encode, envelope, json};

pub const HOST_QUEUE_BYTES: usize = 64 * 1024 * 1024;
pub const SERVICE_QUEUE_BYTES: usize = 8 * 1024 * 1024;
pub const FLUSH_BUDGET: Duration = Duration::from_secs(1);

static STDERR: OnceLock<Queue> = OnceLock::new();

/// Install one best-effort stderr writer for the process.
pub fn stderr(service: &'static str, limit: usize) -> JsonLayer<impl Fn(Vec<u8>)> {
    let queue = STDERR.get_or_init(|| Queue::start(service, limit, std::io::stderr()));
    JsonLayer {
        service,
        writer: |line| queue.send(line),
    }
}

/// Wait at most the supplied budget for accepted lines and drop reports.
pub fn flush(budget: Duration) -> bool {
    STDERR.get().is_none_or(|queue| queue.flush(budget))
}

struct Queue {
    limit: usize,
    lines: mpsc::Sender<Vec<u8>>,
    progress: Arc<Progress>,
}

#[derive(Default)]
struct Progress {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    // Includes the allocation currently owned by the writer.
    retained: usize,
    dropped: u64,
    reporting: bool,
    failed: bool,
}

impl Queue {
    fn start(service: &'static str, limit: usize, writer: impl Write + Send + 'static) -> Self {
        let (lines, receiver) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        let worker = Arc::clone(&progress);
        if std::thread::Builder::new()
            .name("log-writer".into())
            .spawn(move || worker.run(service, receiver, writer))
            .is_err()
        {
            progress.fail();
        }
        Self {
            limit,
            lines,
            progress,
        }
    }

    fn send(&self, line: Vec<u8>) {
        let mut state = self
            .progress
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.failed {
            return;
        }
        if line.capacity() > self.limit - state.retained {
            state.dropped += 1;
            return;
        }
        state.retained += line.capacity();
        if self.lines.send(line).is_err() {
            state.failed = true;
            self.progress.changed.notify_all();
        }
    }

    fn flush(&self, budget: Duration) -> bool {
        let start = Instant::now();
        let mut state = self
            .progress
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while !state.failed && (state.retained != 0 || state.reporting || state.dropped != 0) {
            let remaining = budget.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return false;
            }
            (state, _) = self
                .progress
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
        }
        !state.failed
    }
}

impl Progress {
    fn fail(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .failed = true;
        self.changed.notify_all();
    }

    fn run(&self, service: &str, lines: mpsc::Receiver<Vec<u8>>, mut writer: impl Write) {
        for line in lines {
            if !write_line(&mut writer, &line) {
                self.fail();
                return;
            }
            let capacity = line.capacity();
            drop(line);
            let dropped = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                state.retained -= capacity;
                state.reporting = state.dropped != 0;
                std::mem::take(&mut state.dropped)
            };
            if dropped != 0 {
                let mut report = envelope(service, Severity::Warn.as_str());
                report["message"] = json!("log events dropped");
                report["fields_json"] = Value::String(json!({"dropped": dropped}).to_string());
                if !write_line(&mut writer, &encode(&report)) {
                    self.fail();
                    return;
                }
                self.state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .reporting = false;
            }
            self.changed.notify_all();
        }
    }
}

// Unlike write_all, stop even on repeated interruptions.
fn write_line(writer: &mut impl Write, mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        match writer.write(bytes) {
            Ok(0) | Err(_) => return false,
            Ok(n) => bytes = &bytes[n..],
        }
    }
    true
}

#[cfg(test)]
mod tests;
