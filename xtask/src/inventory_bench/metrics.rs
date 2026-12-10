//! Request measurements and the worker hold rules.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio::time::Instant;

use super::config::Break;
use super::cpu::CpuUse;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operation {
    Move,
    Adjust,
    Status,
    CurrentRead,
}

pub(super) const OPERATIONS: [Operation; 4] = [
    Operation::Move, Operation::Adjust, Operation::Status, Operation::CurrentRead,
];

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::Adjust => "adjust",
            Self::Status => "status",
            Self::CurrentRead => "current_read",
        }
    }
}

pub(super) enum Outcome {
    Completed,
    Refused(String),
    Unknown,
    Transport { unauthorized: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reply {
    None,
    Full,
    Incomplete,
    StatusHeaders,
}

pub(super) struct Measurement {
    pub operation: Operation,
    pub latency: Duration,
    pub outcome: Outcome,
    pub reply: Reply,
}

#[derive(Default)]
pub(super) struct InFlight {
    active_workers: Cell<usize>,
    deadline: Cell<Option<Instant>>,
    current: AtomicUsize,
    peak: AtomicUsize,
    sent: AtomicUsize,
}

impl InFlight {
    pub fn set_window(&self, workers: usize, deadline: Instant) {
        self.active_workers.set(workers);
        self.deadline.set(Some(deadline));
    }

    pub fn can_send(&self, worker: usize) -> bool {
        worker < self.active_workers.get()
            && self.deadline.get().is_some_and(|deadline| Instant::now() < deadline)
    }

    pub fn start_call(&self) {
        let current = self.current.fetch_add(1, Relaxed) + 1;
        self.peak.fetch_max(current, Relaxed);
        self.sent.fetch_add(1, Relaxed);
    }

    pub fn finish_call(&self) {
        self.current.fetch_sub(1, Relaxed);
    }

    pub fn finish_step(&self, crossed_boundary: bool) -> (usize, usize) {
        let current = self.current.load(Relaxed);
        let next_peak = current + usize::from(crossed_boundary);
        (self.peak.swap(next_peak, Relaxed), self.sent.swap(0, Relaxed))
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) enum CapReason {
    #[serde(rename = "bench count")]
    BenchCount,
    #[serde(rename = "stream limit")]
    StreamLimit,
}

impl CapReason {
    pub fn name(self) -> &'static str {
        match self {
            Self::BenchCount => "bench count",
            Self::StreamLimit => "stream limit",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct Latency {
    p50_ms: Option<f64>,
    p95_ms: Option<f64>,
    p99_ms: Option<f64>,
}

#[derive(Debug, Serialize)]
struct OperationReport {
    count: usize,
    #[serde(flatten)]
    latency: Latency,
}

/// The load on the bench during one step.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub(super) struct BenchLoad {
    pub connections: usize,
    pub highest_in_flight_per_connection: usize,
    pub bench_cpu: CpuUse,
    pub bench_near_limit: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct Step {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub duration_seconds: f64,
    pub send_window_seconds: f64,
    pub drain_seconds: f64,
    pub workers: usize,
    pub highest_in_flight: usize,
    #[serde(flatten)]
    pub bench: BenchLoad,
    pub client_capped: bool,
    pub cap_reason: Option<CapReason>,
    pub requests_sent: usize,
    pub completed: usize,
    pub refused_by_code: BTreeMap<String, usize>,
    pub unknown_results: usize,
    pub transport_errors: usize,
    pub http_401: usize,
    pub header_only_status_replies: usize,
    session_resends: Option<usize>,
    pub requests_per_second: f64,
    /// Completed current reads per second.
    pub reads_per_second: f64,
    /// Completed moves, adjustments and status changes per second.
    pub writes_per_second: f64,
    #[serde(flatten)]
    pub latency: Latency,
    pub max_ms: Option<f64>,
    operations: BTreeMap<&'static str, OperationReport>,
}

#[derive(Default)]
pub(super) struct Replies {
    samples: Vec<(Duration, Operation)>,
    counts: [usize; OPERATIONS.len()],
    sample_counts: [usize; OPERATIONS.len()],
    http_replies: usize,
    completed: [usize; OPERATIONS.len()],
    refusals: BTreeMap<String, usize>,
    unknown: usize,
    transport: usize,
    http_401: usize,
    header_only_status_replies: usize,
    within_p95: usize,
}

impl Replies {
    pub fn record(&mut self, measurement: Measurement, p95_limit: Duration) {
        let index = measurement.operation as usize;
        self.counts[index] += 1;
        self.http_replies += usize::from(measurement.reply != Reply::None);
        if matches!(measurement.reply, Reply::Full | Reply::StatusHeaders) {
            self.sample_counts[index] += 1;
            self.within_p95 += usize::from(measurement.latency <= p95_limit);
            self.header_only_status_replies += usize::from(measurement.reply == Reply::StatusHeaders);
            self.samples.push((measurement.latency, measurement.operation));
        }
        match measurement.outcome {
            Outcome::Completed => self.completed[index] += 1,
            Outcome::Refused(code) => *self.refusals.entry(code).or_default() += 1,
            Outcome::Unknown => self.unknown += 1,
            Outcome::Transport { unauthorized } => {
                self.transport += 1;
                self.http_401 += usize::from(unauthorized);
            }
        }
    }

    fn completed(&self) -> usize {
        self.completed.iter().sum()
    }
}

#[derive(Clone, Copy)]
pub(super) struct StepWindow {
    pub offset: Duration,
    pub send: Duration,
    pub drain: Duration,
}

impl StepWindow {
    fn elapsed(self) -> Duration {
        self.send + self.drain
    }
}

pub(super) struct CapturedStep {
    window: StepWindow,
    workers: usize,
    highest_in_flight: usize,
    bench: BenchLoad,
    requests_sent: usize,
    cap_reason: Option<CapReason>,
    replies: Replies,
}

impl CapturedStep {
    pub fn new(
        window: StepWindow,
        workers: usize,
        in_flight: &InFlight,
        bench: BenchLoad,
        above_stream_limit: bool,
        replies: Replies,
        crossed_boundary: bool,
    ) -> Self {
        let (highest_in_flight, requests_sent) = in_flight.finish_step(crossed_boundary);
        let cap_reason = if above_stream_limit {
            Some(CapReason::StreamLimit)
        } else if highest_in_flight < workers {
            Some(CapReason::BenchCount)
        } else {
            None
        };
        Self { window, workers, highest_in_flight, bench, requests_sent, cap_reason, replies }
    }

    fn rate(&self) -> Rate {
        let elapsed_micros = u64::try_from(self.window.elapsed().as_micros())
            .unwrap_or(u64::MAX).max(1);
        Rate { completed: self.replies.completed(), elapsed_micros }
    }

    pub fn report(self, burst_start: DateTime<Utc>) -> Step {
        let CapturedStep { window, workers, highest_in_flight, bench, requests_sent, cap_reason, mut replies } = self;
        let start = burst_start + window.offset;
        let end = start + window.elapsed();
        replies.samples.sort_unstable_by_key(|sample| sample.0);
        let operations = OPERATIONS.into_iter().map(|operation| {
            let index = operation as usize;
            let samples = replies.samples.iter()
                .filter(|sample| sample.1 == operation)
                .map(|sample| sample.0);
            let count = replies.counts[index];
            let latency = latency(replies.sample_counts[index], samples);
            (operation.name(), OperationReport { count, latency })
        }).collect();
        let duration_seconds = window.elapsed().as_secs_f64();
        let completed = replies.completed();
        let reads = replies.completed[Operation::CurrentRead as usize];
        Step {
            start,
            end,
            duration_seconds,
            send_window_seconds: window.send.as_secs_f64(),
            drain_seconds: window.drain.as_secs_f64(),
            workers,
            highest_in_flight,
            bench,
            client_capped: cap_reason.is_some(),
            cap_reason,
            requests_sent,
            completed,
            refused_by_code: replies.refusals,
            unknown_results: replies.unknown,
            transport_errors: replies.transport,
            http_401: replies.http_401,
            header_only_status_replies: replies.header_only_status_replies,
            session_resends: None,
            requests_per_second: per_second(completed, duration_seconds),
            reads_per_second: per_second(reads, duration_seconds),
            writes_per_second: per_second(completed - reads, duration_seconds),
            latency: latency(replies.samples.len(), replies.samples.iter().map(|sample| sample.0)),
            max_ms: replies.samples.last().map(|sample| milliseconds(sample.0)),
            operations,
        }
    }
}

fn latency(count: usize, sorted: impl Iterator<Item = Duration> + Clone) -> Latency {
    Latency {
        p50_ms: percentile(count, sorted.clone(), 50).map(milliseconds),
        p95_ms: percentile(count, sorted.clone(), 95).map(milliseconds),
        p99_ms: percentile(count, sorted, 99).map(milliseconds),
    }
}

fn percentile(
    count: usize,
    mut sorted: impl Iterator<Item = Duration>,
    percent: usize,
) -> Option<Duration> {
    let rank = percentile_rank(count, percent);
    rank.checked_sub(1).and_then(|index| sorted.nth(index))
}

fn percentile_rank(count: usize, percent: usize) -> usize {
    (count * percent).div_ceil(100)
}

#[expect(clippy::cast_precision_loss, reason = "a step completes far fewer than 2^52 requests")]
fn per_second(count: usize, seconds: f64) -> f64 {
    count as f64 / seconds
}

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

impl Step {
    pub fn table_line(&self, burst: usize, index: usize) -> String {
        let format_ms = |value: Option<f64>| value.map_or_else(|| "-".into(), |ms| format!("{ms:.3}"));
        let times = |latency: Latency| format!(
            "{}/{}/{}", format_ms(latency.p50_ms), format_ms(latency.p95_ms), format_ms(latency.p99_ms),
        );
        let refusals = self.refused_by_code.iter().map(|(code, count)| format!("{code}={count}"))
            .collect::<Vec<_>>().join(",");
        let operations = OPERATIONS.into_iter().map(|operation| {
            let result = &self.operations[operation.name()];
            format!("{}/{}", result.count, times(result.latency))
        }).collect::<Vec<_>>().join(" ");
        let cpu = self.bench.bench_cpu;
        format!(
            "{burst} {index} {} {} {:.6} {:.6} {:.6} {} {} {} {} {} {} {} {} {} {} null {:.2} {:.2} {:.2} {}/{} {operations} {} {} {:.2} {:.2} {:.2}/{} {}",
            self.start.to_rfc3339(), self.end.to_rfc3339(), self.duration_seconds,
            self.send_window_seconds, self.drain_seconds, self.workers,
            self.highest_in_flight,
            self.cap_reason.map_or_else(|| "-".into(), |reason| format!("client capped ({})", reason.name())),
            self.requests_sent, self.completed,
            if refusals.is_empty() { "-" } else { &refusals },
            self.unknown_results, self.transport_errors, self.http_401,
            self.header_only_status_replies, self.requests_per_second,
            self.reads_per_second, self.writes_per_second,
            times(self.latency), format_ms(self.max_ms),
            self.bench.connections, self.bench.highest_in_flight_per_connection,
            cpu.process_cores, cpu.busiest_thread_cores, cpu.machine_busy_cores, cpu.machine_cores,
            if self.bench.bench_near_limit { "yes" } else { "no" },
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Rule {
    ErrorShare,
    ThroughputGain,
    P95,
}

#[derive(Debug, Serialize)]
pub(super) struct Hold {
    pub breaking_step: usize,
    rules: Vec<Rule>,
    pub workers_held: usize,
}

#[derive(Clone, Copy)]
struct Rate {
    completed: usize,
    elapsed_micros: u64,
}

pub(super) struct BreakTracker {
    previous: Option<(usize, Rate)>,
    preceding_workers: usize,
    consecutive: usize,
}

impl BreakTracker {
    pub fn new(workers: usize) -> Self {
        Self { previous: None, preceding_workers: workers, consecutive: 0 }
    }

    pub fn evaluate(&mut self, config: &Break, index: usize, step: &CapturedStep) -> Option<Hold> {
        let rules = breaking_rules(config, self.previous.map(|(_, rate)| rate), step);
        if rules.is_empty() {
            self.consecutive = 0;
        } else {
            if self.consecutive == 0 {
                self.preceding_workers = self.previous.map_or(step.workers, |(workers, _)| workers);
            }
            self.consecutive += 1;
        }
        self.previous = Some((step.workers, step.rate()));
        (self.consecutive == config.consecutive_steps).then_some(Hold {
            breaking_step: index,
            rules,
            workers_held: self.preceding_workers,
        })
    }
}

fn breaking_rules(config: &Break, previous: Option<Rate>, step: &CapturedStep) -> Vec<Rule> {
    let replies = &step.replies;
    if replies.http_replies < config.minimum_replies {
        return Vec::new();
    }
    let mut rules = Vec::new();
    let outcomes: usize = replies.counts.iter().sum();
    let error_share = (outcomes - replies.completed()) as f64 / outcomes as f64;
    if error_share > config.error_share {
        rules.push(Rule::ErrorShare);
    }
    if step.cap_reason.is_none() && previous.is_some_and(|previous| {
        let rate = step.rate();
        let current_rate = rate.completed as u128 * u128::from(previous.elapsed_micros);
        let previous_rate = previous.completed as u128 * u128::from(rate.elapsed_micros);
        config.throughput_gain.shortfall(current_rate, previous_rate)
    }) {
        rules.push(Rule::ThroughputGain);
    }
    // Nearest-rank p95 exceeds the limit if too few samples are at or below it.
    if replies.within_p95 < percentile_rank(replies.samples.len(), 95) {
        rules.push(Rule::P95);
    }
    rules
}

#[cfg(test)]
mod tests {
    use super::*;

    const P95: Duration = Duration::from_secs(2);

    fn step(workers: usize, completed: usize, refused: usize, slow: bool, capped: bool) -> CapturedStep {
        let counter = InFlight::default();
        for _ in 0..workers {
            counter.start_call();
        }
        let mut replies = Replies::default();
        for _ in 0..completed {
            replies.record(Measurement {
                operation: Operation::Move,
                latency: Duration::from_millis(if slow { 3_000 } else { 5 }),
                outcome: Outcome::Completed,
                reply: Reply::Full,
            }, P95);
        }
        for _ in 0..refused {
            replies.record(Measurement {
                operation: Operation::Status,
                latency: Duration::from_millis(5),
                outcome: Outcome::Refused("invalid_input".into()),
                reply: Reply::Full,
            }, P95);
        }
        let window = StepWindow {
            offset: Duration::ZERO,
            send: Duration::from_secs(1),
            drain: Duration::ZERO,
        };
        CapturedStep::new(window, workers, &counter, BenchLoad::default(), capped, replies, false)
    }

    #[test]
    fn break_holds_workers_from_before_two_breaking_steps() {
        let config = Break::default();
        let mut tracker = BreakTracker::new(1);
        assert!(tracker.evaluate(&config, 1, &step(1, 30, 0, false, false)).is_none());
        assert!(tracker.evaluate(&config, 2, &step(2, 40, 1, false, false)).is_none());
        let hold = tracker.evaluate(&config, 3, &step(4, 60, 0, true, false)).unwrap();
        assert_eq!(hold.breaking_step, 3);
        assert_eq!(hold.workers_held, 1);
        assert_eq!(hold.rules, [Rule::P95]);
    }

    #[test]
    fn fewer_than_twenty_replies_reset_a_break_even_after_a_bad_first_step() {
        let config = Break::default();
        let mut tracker = BreakTracker::new(1);
        assert!(tracker.evaluate(&config, 1, &step(1, 19, 1, false, false)).is_none());
        assert!(tracker.evaluate(&config, 2, &step(2, 0, 19, true, false)).is_none());
        assert!(tracker.evaluate(&config, 3, &step(4, 19, 1, false, false)).is_none());
        let hold = tracker.evaluate(&config, 4, &step(8, 19, 1, false, false)).unwrap();
        assert_eq!(hold.workers_held, 2);
    }

    #[test]
    fn transport_failures_count_toward_error_share_and_do_not_meet_the_reply_minimum() {
        let config = Break::default();
        let mut under_minimum = step(1, 0, 0, false, false);
        let mut at_minimum = step(1, 20, 0, false, false);
        for sample in [&mut under_minimum, &mut at_minimum] {
            for _ in 0..20 {
                sample.replies.record(Measurement {
                    operation: Operation::Move,
                    latency: Duration::from_millis(5),
                    outcome: Outcome::Transport { unauthorized: false },
                    reply: Reply::None,
                }, P95);
            }
        }
        assert!(breaking_rules(&config, None, &under_minimum).is_empty());
        assert_eq!(breaking_rules(&config, None, &at_minimum), [Rule::ErrorShare]);
    }

    #[test]
    fn http_401_responses_meet_the_reply_minimum() {
        let config = Break::default();
        let mut sample = step(1, 0, 0, false, false);
        let unauthorized = || Measurement {
            operation: Operation::Status,
            latency: Duration::from_millis(5),
            outcome: Outcome::Transport { unauthorized: true },
            reply: Reply::StatusHeaders,
        };
        for _ in 0..19 {
            sample.replies.record(unauthorized(), P95);
        }
        assert!(breaking_rules(&config, None, &sample).is_empty());
        sample.replies.record(unauthorized(), P95);
        assert_eq!(breaking_rules(&config, None, &sample), [Rule::ErrorShare]);
    }

    #[test]
    fn calls_without_http_replies_do_not_contribute_latency() {
        let config = Break { error_share: 1.0, ..Break::default() };
        let mut sample = step(1, 20, 0, false, false);
        for operation in [Operation::Move, Operation::Adjust] {
            sample.replies.record(Measurement {
                operation,
                latency: Duration::from_secs(30),
                outcome: Outcome::Transport { unauthorized: false },
                reply: Reply::None,
            }, P95);
        }
        assert!(breaking_rules(&config, None, &sample).is_empty());
        let report = sample.report(Utc::now());
        assert_eq!(report.transport_errors, 2);
        assert_eq!(report.latency.p95_ms, Some(5.0));
        assert_eq!(report.max_ms, Some(5.0));
        assert_eq!(report.operations["move"].latency.p99_ms, Some(5.0));
        assert_eq!(report.operations["adjust"].count, 1);
        assert_eq!(report.operations["adjust"].latency.p95_ms, None);
    }

    #[test]
    fn body_read_failures_count_as_replies_and_errors_without_latency() {
        let config = Break::default();
        let mut sample = step(1, 18, 0, false, false);
        for operation in [Operation::Move, Operation::Adjust] {
            sample.replies.record(Measurement {
                operation,
                latency: Duration::from_secs(3),
                outcome: Outcome::Transport { unauthorized: false },
                reply: Reply::Incomplete,
            }, P95);
        }

        assert_eq!(breaking_rules(&config, None, &sample), [Rule::ErrorShare]);
        let report = sample.report(Utc::now());
        assert_eq!(report.transport_errors, 2);
        assert_eq!(report.latency.p95_ms, Some(5.0));
        assert_eq!(report.max_ms, Some(5.0));
        assert_eq!(report.operations["move"].latency.p99_ms, Some(5.0));
        assert_eq!(report.operations["adjust"].count, 1);
        assert_eq!(report.operations["adjust"].latency.p95_ms, None);
    }

    #[test]
    fn equal_windows_with_sixty_then_sixty_three_replies_do_not_break() {
        let config = Break::default();
        let previous = step(1, 60, 0, true, false);
        let at_threshold = step(2, 63, 0, false, false);
        let below_threshold = step(2, 62, 0, false, false);
        assert_eq!(
            breaking_rules(&config, Some(previous.rate()), &below_threshold),
            [Rule::ThroughputGain],
        );
        let mut tracker = BreakTracker::new(1);
        assert!(tracker.evaluate(&config, 1, &previous).is_none());
        assert!(tracker.evaluate(&config, 2, &at_threshold).is_none());
    }

    #[test]
    fn a_capped_step_ignores_gain_but_still_judges_errors_and_latency() {
        let config = Break::default();
        let uncapped = step(1, 20, 0, false, false);
        let previous = Some(uncapped.rate());
        assert_eq!(breaking_rules(&config, previous, &uncapped), [Rule::ThroughputGain]);
        let capped = step(2, 20, 0, false, true);
        assert!(breaking_rules(&config, previous, &capped).is_empty());
        let capped_slow = step(4, 20, 1, true, true);
        assert_eq!(
            breaking_rules(&config, previous, &capped_slow),
            [Rule::ErrorShare, Rule::P95],
        );
    }

    #[test]
    fn a_step_reports_completed_reads_and_writes_per_second() {
        let mut sample = step(1, 6, 1, false, false);
        for outcome in [Outcome::Completed, Outcome::Completed, Outcome::Unknown] {
            sample.replies.record(Measurement {
                operation: Operation::CurrentRead,
                latency: Duration::from_millis(5),
                outcome,
                reply: Reply::Full,
            }, P95);
        }
        let report = sample.report(Utc::now());
        assert_eq!(report.duration_seconds, 1.0);
        assert_eq!(
            [report.requests_per_second, report.reads_per_second, report.writes_per_second],
            [8.0, 2.0, 6.0],
        );
    }

    #[test]
    fn latency_uses_nearest_rank_and_leaves_empty_series_null() {
        let values = (1..=100).map(Duration::from_millis);
        let result = latency(100, values);
        assert_eq!([result.p50_ms, result.p95_ms, result.p99_ms], [Some(50.0), Some(95.0), Some(99.0)]);
        let result = latency(3, [1, 3, 9].map(Duration::from_millis).into_iter());
        assert_eq!([result.p50_ms, result.p95_ms, result.p99_ms], [Some(3.0), Some(9.0), Some(9.0)]);
        let result = latency(0, std::iter::empty());
        assert_eq!([result.p50_ms, result.p95_ms, result.p99_ms], [None; 3]);
    }
}
