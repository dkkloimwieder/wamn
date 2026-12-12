//! Run timed inventory workloads through the normal application client.

mod config;
mod connection;
mod cpu;
mod metrics;
mod stock;

use std::io::{BufWriter, ErrorKind, Write as _};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use chrono::{DateTime, Utc};
use clap::ValueEnum;
use futures_util::{StreamExt as _, stream::FuturesUnordered};
use serde::Serialize;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until};

use self::config::{Config, Timings};
use self::connection::{Client, take_load};
use self::cpu::CpuUse;
use self::metrics::{BenchLoad, BreakTracker, CapturedStep, Hold, InFlight, Measurement, Replies, Step, StepWindow};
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
    /// HTTP protocol of each client's connection. Use the protocol that the app offers.
    #[arg(long, value_enum)]
    protocol: Protocol,
    /// HTTP/2 stream limit observed by the operator. Required with h2.
    #[arg(long, required_if_eq("protocol", "h2"))]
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

struct FinishedStep {
    burst_start: DateTime<Utc>,
    first: bool,
    hold: Option<Hold>,
    captured: CapturedStep,
}

struct ReportUpdate {
    step: Option<FinishedStep>,
    saved: oneshot::Sender<()>,
}

/// The highest load on the bench in any step of the run.
#[derive(Debug, Default, Serialize)]
struct BenchRun {
    clients: usize,
    highest_connections: usize,
    highest_in_flight_per_connection: usize,
    highest_cpu: CpuUse,
    steps_near_limit: usize,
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
    end: Option<DateTime<Utc>>,
    worker_reduction: Option<WorkerReduction>,
    bench: BenchRun,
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
        clients.push(Client::open(&url, args.protocol)?);
    }
    std::fs::create_dir_all(&args.out).context("create --out folder")?;
    let report_path = args.out.join("report.json");
    match std::fs::metadata(&report_path) {
        Ok(metadata) => ensure!(!metadata.is_dir(), "report.json is a directory"),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect report.json destination"),
    }
    drop(tempfile::NamedTempFile::new_in(&args.out).context("create report file")?);

    let start = Utc::now();
    let run_start = start.to_rfc3339();
    let (catalog, rows) = stock::load(&clients[0].app).await?;
    let available_rows = rows.len();
    let worker_reduction = (config.workers.maximum > available_rows).then(|| {
        let requested_maximum = config.workers.maximum;
        config.workers.maximum = available_rows;
        config.workers.start = config.workers.start.min(available_rows);
        WorkerReduction { requested_maximum, available_rows, effective_maximum: available_rows }
    });
    let config = Arc::new(config);
    let mut workers = stock::workers(rows, config.workers.maximum);
    let mix = stock::mix(config::weights(&config.mix));
    let work = Work {
        clients: &clients,
        catalog: &catalog,
        mix: &mix,
        adjust_targets: &config.adjust.targets,
        run_start: &run_start,
        url: url.as_str().trim_end_matches('/'),
    };
    let h2_limit = args.stream_limit.filter(|_| args.protocol == Protocol::Http2);
    let mut interrupt = signal(SignalKind::interrupt()).context("listen for SIGINT")?;
    let (reports, updates) = mpsc::channel(1);
    let report_config = Arc::clone(&config);
    let app_url = work.url.to_owned();
    let protocol = args.protocol.name();
    let stream_limit = args.stream_limit;
    let burst_count = timings.bursts.len();
    let writer = tokio::task::spawn_blocking(move || {
        let report = Report {
            config: &report_config,
            app_url: &app_url,
            protocol,
            stream_limit,
            session_resends_note: SESSION_NOTE,
            status_latency_note: STATUS_LATENCY_NOTE,
            start,
            end: None,
            worker_reduction,
            bench: BenchRun {
                clients: report_config.clients,
                ..BenchRun::default()
            },
            bursts: Vec::with_capacity(burst_count),
        };
        write_reports(report, &report_path, updates, Report::print)
    });
    let result = tokio::select! {
        biased;
        _ = interrupt.recv() => None,
        result = async {
            for &duration in &timings.bursts {
                run_burst(&mut workers, &work, &config, &timings, duration, h2_limit, &reports).await?;
                sleep(timings.cooldown).await;
            }
            Ok(())
        } => Some(result),
    };
    // Only a successful run sends the final update.
    if matches!(result, Some(Ok(()))) {
        if finish_report(reports, writer, interrupt.recv()).await? {
            return Ok(());
        }
        std::process::exit(130);
    }
    // If SIGINT arrived during a save, let that save finish before exiting.
    drop(reports);
    writer.await.context("join benchmark report writer")??;
    match result {
        Some(result) => result,
        None => std::process::exit(130),
    }
}

async fn publish_report(
    reports: &mpsc::Sender<ReportUpdate>,
    step: Option<FinishedStep>,
) -> anyhow::Result<()> {
    let (saved, result) = oneshot::channel();
    reports
        .try_send(ReportUpdate { step, saved })
        .context("send report update")?;
    result.await.context("wait for report save")
}

fn write_reports<'a>(
    mut report: Report<'a>,
    path: &Path,
    mut updates: mpsc::Receiver<ReportUpdate>,
    print: impl FnOnce(&Report<'a>, DateTime<Utc>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    while let Some(ReportUpdate { step, saved }) = updates.blocking_recv() {
        if let Some(step) = step {
            report.save_step(step, path)?;
            let _ = saved.send(());
        } else {
            let end = Utc::now();
            report.end = Some(end);
            report.save(path)?;
            let _ = saved.send(());
            return print(&report, end);
        }
    }
    Ok(())
}

async fn finish_report(
    reports: mpsc::Sender<ReportUpdate>,
    writer: JoinHandle<anyhow::Result<()>>,
    interrupt: impl Future<Output = Option<()>>,
) -> anyhow::Result<bool> {
    let saved = publish_report(&reports, None).await;
    drop(reports);
    if let Err(error) = saved {
        writer.await.context("join benchmark report writer")??;
        return Err(error);
    }
    tokio::select! {
        biased;
        _ = interrupt => Ok(false),
        result = writer => {
            result.context("join benchmark report writer")??;
            Ok(true)
        }
    }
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

async fn run_burst(
    workers: &mut [Option<Worker>],
    work: &Work<'_>,
    config: &Config,
    timings: &Timings,
    duration: Duration,
    h2_limit: Option<NonZeroUsize>,
    reports: &mpsc::Sender<ReportUpdate>,
) -> anyhow::Result<()> {
    let mut cpu_sample = cpu::Sample::read()?;
    let clock_start = Instant::now();
    let burst_start = Utc::now();
    let in_flight = InFlight::default();
    let mut pending = FuturesUnordered::new();
    let mut ramping = true;
    let mut count = config.workers.start;
    let mut tracker = BreakTracker::new(count);
    let mut schedule = step_lengths(duration, timings.step).enumerate().peekable();
    let mut offset = Duration::ZERO;
    let mut carry: Option<(Instant, Measurement)> = None;
    let mut drain = Duration::ZERO;
    while let Some((index, length)) = schedule.next() {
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

        let window = StepWindow { offset, send: length, drain };
        let next_sample = cpu::Sample::read()?;
        let load = take_load(work.clients.iter().map(|client| &client.connection));
        let bench_cpu = CpuUse::between(&cpu_sample, &next_sample);
        cpu_sample = next_sample;
        // The client holds requests above the stream limit until the connection can carry them.
        let above_stream_limit = h2_limit.is_some_and(|limit| load.highest_in_flight > limit.get());
        let bench = BenchLoad {
            connections: load.connections,
            highest_in_flight_per_connection: load.highest_in_flight,
            bench_cpu,
            bench_near_limit: bench_cpu.near_limit(),
        };
        let step = CapturedStep::new(window, count, &in_flight, bench, above_stream_limit, replies, carry.is_some());
        let mut hold = None;
        if ramping {
            hold = tracker.evaluate(&config.stop, index + 1, &step);
            count = hold.as_ref().map_or_else(
                || next_count(count, &config.workers),
                |hold| hold.workers_held,
            );
            ramping = hold.is_none();
        }
        publish_report(
            reports,
            Some(FinishedStep {
                burst_start,
                first: index == 0,
                hold,
                captured: step,
            }),
        )
        .await?;
        offset += length;
    }
    Ok(())
}

impl Report<'_> {
    fn save_step(&mut self, finished: FinishedStep, path: &Path) -> anyhow::Result<()> {
        let FinishedStep { burst_start, first, hold, captured } = finished;
        let step = captured.report(burst_start);
        let load = step.bench;
        self.bench.highest_connections = self.bench.highest_connections.max(load.connections);
        self.bench.highest_in_flight_per_connection =
            self.bench.highest_in_flight_per_connection.max(load.highest_in_flight_per_connection);
        self.bench.highest_cpu = self.bench.highest_cpu.max(load.bench_cpu);
        self.bench.steps_near_limit += usize::from(load.bench_near_limit);
        if first {
            self.bursts.push(Burst {
                start: burst_start,
                end: step.end,
                hold: None,
                steps: Vec::new(),
            });
        }
        let burst = self.bursts.last_mut().expect("a burst starts with its first step");
        if hold.is_some() {
            burst.hold = hold;
        }
        burst.end = step.end;
        burst.steps.push(step);
        self.save(path)
    }

    fn save(&self, path: &Path) -> anyhow::Result<()> {
        let folder = path.parent().context("find report folder")?;
        let mut file = tempfile::NamedTempFile::new_in(folder).context("create report file")?;
        {
            let mut output = BufWriter::new(file.as_file_mut());
            serde_json::to_writer_pretty(&mut output, self).context("write report.json")?;
            writeln!(output).context("finish report.json")?;
            output.flush().context("flush report.json")?;
        }
        file.persist(path).map_err(|error| error.error).context("save report.json")?;
        Ok(())
    }

    fn print(&self, end: DateTime<Utc>) -> anyhow::Result<()> {
        let stdout = std::io::stdout();
        let mut output = stdout.lock();
        if let Some(reduction) = &self.worker_reduction {
            writeln!(output, "Reduced worker maximum from {} to {} for {} inventory rows",
                reduction.requested_maximum, reduction.effective_maximum, reduction.available_rows)?;
        }
        writeln!(output, "Inventory benchmark for {} from {} to {}",
            self.app_url, self.start.to_rfc3339(), end.to_rfc3339())?;
        let stream_limit = self.stream_limit.map_or_else(|| "not recorded".into(), |limit| limit.to_string());
        writeln!(output, "Protocol {} | stream limit {} | {}", self.protocol, stream_limit, self.session_resends_note)?;
        writeln!(output, "{}", self.status_latency_note)?;
        writeln!(output, "Configuration {}", serde_json::to_string(self.config)?)?;
        writeln!(output, "burst step start end seconds send_seconds drain_seconds workers peak cap sent completed refusals unknown transport http_401 header_only resends req/s reads/s writes/s p50/p95/p99/max_ms move:N/p50/p95/p99 adjust:N/p50/p95/p99 status:N/p50/p95/p99 current_read:N/p50/p95/p99 connections connection_peak bench_cores thread_cores machine_busy/cores bench_near_limit")?;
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
        let bench = &self.bench;
        let cpu = &bench.highest_cpu;
        writeln!(output,
            "Bench run, highest step values: {} clients | {} connections | {} in flight per connection | bench {:.2} cores, busiest thread {:.2} cores | machine {:.2} of {} cores busy | near its CPU limit in {} steps",
            bench.clients, bench.highest_connections, bench.highest_in_flight_per_connection,
            cpu.process_cores, cpu.busiest_thread_cores, cpu.machine_busy_cores, cpu.machine_cores,
            bench.steps_near_limit)?;
        output.flush().context("flush benchmark table")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
