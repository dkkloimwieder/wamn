//! Run timed inventory workloads through the normal application client.

mod config;
mod metrics;
mod stock;

use std::io::{ErrorKind, Write as _};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use chrono::{DateTime, Utc};
use clap::ValueEnum;
use futures_util::{StreamExt as _, stream::FuturesUnordered};
use serde::Serialize;
use tokio::time::{Instant, sleep, sleep_until};
use wamn_cli::AppClient;

use self::config::{Config, Timings};
use self::metrics::{BreakTracker, CapturedStep, Hold, InFlight, Measurement, Replies, Step, StepWindow};
use self::stock::{Work, Worker};
use crate::example_data::app_url;

const SESSION_NOTE: &str = "AppClient handles session renewal internally. The number of resends is unavailable.";
const STATUS_LATENCY_NOTE: &str = "For non-2xx HTTP status replies, the benchmark measures latency through the response headers. See header_only_status_replies in each step.";

#[derive(clap::Args, Debug)]
pub(super) struct Args {
    /// Base URL of the wamn-inventory API.
    #[arg(long)]
    app_url: String,
    /// YAML configuration file.
    #[arg(long)]
    config: PathBuf,
    /// Folder for report.json.
    #[arg(long)]
    out: PathBuf,
    /// HTTP protocol observed by the operator.
    #[arg(long, value_enum)]
    protocol: Option<Protocol>,
    /// HTTP/2 stream limit observed by the operator.
    #[arg(long)]
    stream_limit: Option<NonZeroUsize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum Protocol {
    #[value(name = "http/1.1")]
    Http11,
    #[value(name = "h2")]
    Http2,
}

impl Protocol {
    fn name(self) -> &'static str {
        match self {
            Self::Http11 => "http/1.1",
            Self::Http2 => "h2",
        }
    }
}

#[derive(Debug, Serialize)]
struct WorkerReduction {
    requested_maximum: usize,
    available_rows: usize,
    effective_maximum: usize,
}

#[derive(Debug, Serialize)]
struct Burst {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    hold: Option<Hold>,
    steps: Vec<Step>,
}

#[derive(Debug, Serialize)]
struct Report<'a> {
    config: &'a Config,
    app_url: &'a str,
    protocol: &'static str,
    stream_limit: Option<NonZeroUsize>,
    session_resends_note: &'static str,
    status_latency_note: &'static str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    worker_reduction: Option<WorkerReduction>,
    bursts: Vec<Burst>,
}

pub(super) async fn run(args: &Args) -> anyhow::Result<()> {
    let input = std::fs::read_to_string(&args.config).context("read --config file")?;
    let (mut config, timings) = config::parse(&input)?;
    let url = app_url(&args.app_url)?;
    ensure!(
        url.path().trim_end_matches('/').ends_with("/wamn-inventory/api"),
        "--app-url must end with /wamn-inventory/api"
    );
    let mut clients = Vec::new();
    clients.try_reserve_exact(config.clients).context("allocate configured clients")?;
    for _ in 0..config.clients {
        clients.push(AppClient::from_env(&url)
            .map_err(|_| anyhow::anyhow!("load application CLI credentials"))?);
    }
    std::fs::create_dir_all(&args.out).context("create --out folder")?;
    let report_path = args.out.join("report.json");
    match std::fs::metadata(&report_path) {
        Ok(metadata) => ensure!(!metadata.is_dir(), "report.json is a directory"),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect report.json destination"),
    }
    let mut file = tempfile::NamedTempFile::new_in(&args.out).context("create report file")?;

    let start = Utc::now();
    let run_start = start.to_rfc3339();
    let (catalog, rows) = stock::load(&clients[0]).await?;
    let available_rows = rows.len();
    let worker_reduction = (config.workers.maximum > available_rows).then(|| {
        let requested_maximum = config.workers.maximum;
        config.workers.maximum = available_rows;
        config.workers.start = config.workers.start.min(available_rows);
        WorkerReduction { requested_maximum, available_rows, effective_maximum: available_rows }
    });
    let mut workers = stock::workers(rows, config.workers.maximum);
    let mix = stock::mix(config::weights(&config.mix));
    let work = Work {
        clients: &clients,
        catalog: &catalog,
        mix: &mix,
        second_target: &config.adjust.second_target,
        run_start: &run_start,
        url: url.as_str().trim_end_matches('/'),
    };
    let h2_limit = args.stream_limit.filter(|_| args.protocol == Some(Protocol::Http2));
    let mut bursts = Vec::with_capacity(timings.bursts.len());
    for &duration in &timings.bursts {
        bursts.push(run_burst(&mut workers, &work, &config, &timings, duration, h2_limit).await?);
        sleep(timings.cooldown).await;
    }
    let report = Report {
        config: &config,
        app_url: work.url,
        protocol: args.protocol.map_or("not recorded", Protocol::name),
        stream_limit: args.stream_limit,
        session_resends_note: SESSION_NOTE,
        status_latency_note: STATUS_LATENCY_NOTE,
        start,
        end: Utc::now(),
        worker_reduction,
        bursts,
    };
    let printed = report.print();
    serde_json::to_writer_pretty(&mut file, &report).context("write report.json")?;
    writeln!(file).context("finish report.json")?;
    file.persist(&report_path)
        .map_err(|error| error.error).context("save report.json")?;
    printed
}

fn step_lengths(mut remaining: Duration, step: Duration) -> impl Iterator<Item = Duration> {
    std::iter::from_fn(move || {
        let duration = remaining.min(step);
        remaining -= duration;
        (!duration.is_zero()).then_some(duration)
    })
}

fn next_count(current: usize, workers: &config::Workers) -> usize {
    current.saturating_mul(workers.multiply).min(workers.maximum)
}

fn exceeds_stream_limit(workers: usize, clients: usize, limit: Option<NonZeroUsize>) -> bool {
    limit.is_some_and(|limit| workers.div_ceil(clients) > limit.get())
}

async fn run_burst(
    workers: &mut [Option<Worker>],
    work: &Work<'_>,
    config: &Config,
    timings: &Timings,
    duration: Duration,
    h2_limit: Option<NonZeroUsize>,
) -> anyhow::Result<Burst> {
    let clock_start = Instant::now();
    let burst_start = Utc::now();
    let in_flight = InFlight::default();
    let mut pending = FuturesUnordered::new();
    let mut step_reports = Vec::new();
    let mut hold = None;
    let mut count = config.workers.start;
    let mut tracker = BreakTracker::new(count);
    let mut schedule = step_lengths(duration, timings.step).peekable();
    let mut offset = Duration::ZERO;
    let mut carry: Option<(Instant, Measurement)> = None;
    let mut drain = Duration::ZERO;
    while let Some(length) = schedule.next() {
        let deadline = clock_start + (offset + length);
        let timer = sleep_until(deadline);
        tokio::pin!(timer);
        in_flight.set_window(count, deadline);
        for available in &mut workers[..count] {
            if let Some(worker) = available.take() {
                pending.push(stock::request(worker, work, &in_flight));
            }
        }

        let mut replies = Replies::default();
        let last_step = schedule.peek().is_none();
        if carry.as_ref().is_some_and(|(finished, _)| *finished < deadline || last_step)
            && let Some((finished, measurement)) = carry.take()
        {
            replies.record(measurement, timings.p95);
            drain = drain.max(finished.saturating_duration_since(deadline));
        }
        while carry.is_none() && Instant::now() < deadline {
            tokio::select! {
                biased;
                () = &mut timer => break,
                Some((worker, measurement)) = pending.next() => {
                    if let Some((finished, measurement)) = measurement {
                        if finished >= deadline && !last_step {
                            carry = Some((finished, measurement));
                            let index = worker.index;
                            workers[index] = Some(worker);
                            break;
                        }
                        replies.record(measurement, timings.p95);
                        drain = drain.max(finished.saturating_duration_since(deadline));
                        if in_flight.can_send(worker.index) {
                            pending.push(stock::request(worker, work, &in_flight));
                            continue;
                        }
                    }
                    let index = worker.index;
                    workers[index] = Some(worker);
                }
            }
        }

        if last_step {
            in_flight.set_window(0, deadline);
            while let Some((worker, measurement)) = pending.next().await {
                if let Some((finished, measurement)) = measurement {
                    replies.record(measurement, timings.p95);
                    drain = drain.max(finished.saturating_duration_since(deadline));
                }
                let index = worker.index;
                workers[index] = Some(worker);
            }
        }

        let above_stream_limit = exceeds_stream_limit(count, config.clients, h2_limit);
        let window = StepWindow { offset, send: length, drain };
        let step = CapturedStep::new(window, count, &in_flight, above_stream_limit, replies, carry.is_some());
        if hold.is_none() {
            hold = tracker.evaluate(&config.stop, step_reports.len() + 1, &step);
            count = hold.as_ref().map_or_else(|| next_count(count, &config.workers), |hold| hold.workers_held);
        }
        step_reports.push(tokio::task::spawn_blocking(move || step.report(burst_start)));
        offset += length;
    }
    let mut steps = Vec::with_capacity(step_reports.len());
    for report in step_reports {
        steps.push(report.await.context("calculate inventory bench step percentiles")?);
    }
    Ok(Burst {
        start: burst_start,
        end: burst_start + (duration + drain),
        hold,
        steps,
    })
}

impl Report<'_> {
    fn print(&self) -> anyhow::Result<()> {
        let stdout = std::io::stdout();
        let mut output = stdout.lock();
        if let Some(reduction) = &self.worker_reduction {
            writeln!(output, "Reduced worker maximum from {} to {} for {} inventory rows",
                reduction.requested_maximum, reduction.effective_maximum, reduction.available_rows)?;
        }
        writeln!(output, "Inventory benchmark for {} from {} to {}",
            self.app_url, self.start.to_rfc3339(), self.end.to_rfc3339())?;
        let stream_limit = self.stream_limit.map_or_else(|| "not recorded".into(), |limit| limit.to_string());
        writeln!(output, "Protocol {} | stream limit {} | {}", self.protocol, stream_limit, self.session_resends_note)?;
        writeln!(output, "{}", self.status_latency_note)?;
        writeln!(output, "Configuration {}", serde_json::to_string(self.config)?)?;
        writeln!(output, "burst step start end seconds send_seconds drain_seconds workers peak cap sent completed refusals unknown transport http_401 header_only resends req/s p50/p95/p99/max_ms move:N/p50/p95/p99 adjust:N/p50/p95/p99 status:N/p50/p95/p99 current_read:N/p50/p95/p99")?;
        for (index, burst) in self.bursts.iter().enumerate() {
            let number = index + 1;
            writeln!(output, "Burst {number} from {} to {}", burst.start.to_rfc3339(), burst.end.to_rfc3339())?;
            for (index, step) in burst.steps.iter().enumerate() {
                writeln!(output, "{}", step.table_line(number, index + 1))?;
            }
            if let Some(hold) = &burst.hold {
                writeln!(output, "Hold {}", serde_json::to_string(hold)?)?;
            }
        }
        output.flush().context("flush benchmark table")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
