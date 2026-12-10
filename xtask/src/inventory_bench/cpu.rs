//! CPU use of the bench process, its busiest thread and the bench machine, read from /proc.

use std::collections::BTreeMap;
use std::time::Instant;

use anyhow::Context as _;
use serde::Serialize;

/// The share of the machine's cores, or of one core for a thread, at which the bench can limit the result.
const NEAR_LIMIT: f64 = 0.8;

/// CPU counters at one time, in clock ticks.
pub(super) struct Sample {
    at: Instant,
    process: u64,
    threads: BTreeMap<u32, u64>,
    machine_busy: u64,
    machine_total: u64,
    machine_cores: usize,
}

impl Sample {
    pub fn read() -> anyhow::Result<Self> {
        let at = Instant::now();
        let process = task_ticks(
            &std::fs::read_to_string("/proc/self/stat").context("read bench process CPU")?,
        )?;
        let mut threads = BTreeMap::new();
        for entry in std::fs::read_dir("/proc/self/task").context("list bench threads")? {
            let entry = entry.context("list bench threads")?;
            let Ok(id) = entry.file_name().to_string_lossy().parse() else {
                continue;
            };
            // A thread can end between the listing and the read.
            let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            threads.insert(id, task_ticks(&stat)?);
        }
        let machine = std::fs::read_to_string("/proc/stat").context("read machine CPU")?;
        let (machine_busy, machine_total) = machine
            .lines()
            .next()
            .and_then(machine_ticks)
            .context("parse machine CPU")?;
        let machine_cores = machine
            .lines()
            .filter(|line| {
                line.strip_prefix("cpu")
                    .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
            })
            .count();
        Ok(Self {
            at,
            process,
            threads,
            machine_busy,
            machine_total,
            machine_cores,
        })
    }
}

/// User and system ticks from a /proc stat line of a process or thread.
fn task_ticks(stat: &str) -> anyhow::Result<u64> {
    // The command name in parentheses can hold spaces, so count the fields after it.
    let (_, fields) = stat.rsplit_once(')').context("parse bench CPU")?;
    let mut fields = fields.split_whitespace().skip(11).map(str::parse::<u64>);
    let mut next = || {
        fields
            .next()
            .and_then(Result::ok)
            .context("parse bench CPU")
    };
    Ok(next()? + next()?)
}

/// Busy and total ticks from the `cpu` line of /proc/stat.
fn machine_ticks(line: &str) -> Option<(u64, u64)> {
    let mut fields = line
        .strip_prefix("cpu ")?
        .split_whitespace()
        .map(str::parse::<u64>);
    // user nice system idle iowait irq softirq steal. Guest time is part of user time.
    let mut ticks = [0_u64; 8];
    for value in &mut ticks {
        *value = fields.next()?.ok()?;
    }
    let total = ticks.iter().sum::<u64>();
    Some((total - ticks[3] - ticks[4], total))
}

/// CPU use between two samples.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub(super) struct CpuUse {
    pub process_cpu_seconds: f64,
    pub process_cores: f64,
    pub busiest_thread_cores: f64,
    pub machine_busy_cores: f64,
    pub machine_cores: usize,
}

impl CpuUse {
    /// The bench process, one of its threads or the machine used at least 80 percent of its CPU.
    #[expect(
        clippy::cast_precision_loss,
        reason = "core counts stay far below 2^52"
    )]
    pub fn near_limit(&self) -> bool {
        let limit = NEAR_LIMIT * self.machine_cores as f64;
        self.process_cores >= limit
            || self.busiest_thread_cores >= NEAR_LIMIT
            || self.machine_busy_cores >= limit
    }

    /// The highest value of each field.
    pub fn max(self, other: Self) -> Self {
        Self {
            process_cpu_seconds: self.process_cpu_seconds.max(other.process_cpu_seconds),
            process_cores: self.process_cores.max(other.process_cores),
            busiest_thread_cores: self.busiest_thread_cores.max(other.busiest_thread_cores),
            machine_busy_cores: self.machine_busy_cores.max(other.machine_busy_cores),
            machine_cores: self.machine_cores.max(other.machine_cores),
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "tick and core counts stay far below 2^52"
    )]
    pub fn between(start: &Sample, end: &Sample) -> Self {
        let seconds = end.at.saturating_duration_since(start.at).as_secs_f64();
        let per_tick = 1.0 / rustix::param::clock_ticks_per_second() as f64;
        let cores = |ticks: u64| {
            if seconds > 0.0 {
                ticks as f64 * per_tick / seconds
            } else {
                0.0
            }
        };
        let process_cpu_seconds = end.process.saturating_sub(start.process) as f64 * per_tick;
        // A thread that started after the first sample counts from zero.
        let busiest_thread = end
            .threads
            .iter()
            .map(|(id, ticks)| ticks.saturating_sub(start.threads.get(id).copied().unwrap_or(0)))
            .max()
            .unwrap_or(0);
        let machine_total = end.machine_total.saturating_sub(start.machine_total);
        let machine_busy_cores = if machine_total == 0 {
            0.0
        } else {
            end.machine_busy.saturating_sub(start.machine_busy) as f64 / machine_total as f64
                * end.machine_cores as f64
        };
        let process_cores = cores(end.process.saturating_sub(start.process));
        Self {
            process_cpu_seconds,
            process_cores,
            busiest_thread_cores: cores(busiest_thread),
            machine_busy_cores,
            machine_cores: end.machine_cores,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn reads_this_process_and_machine() {
        let sample = Sample::read().unwrap();
        assert!(sample.machine_cores > 0);
        assert!(!sample.threads.is_empty());
    }

    #[test]
    fn near_limit_when_the_process_a_thread_or_the_machine_passes_eighty_percent() {
        let tick = rustix::param::clock_ticks_per_second();
        let start = Sample {
            at: Instant::now(),
            process: 0,
            threads: BTreeMap::from([(1, 0), (2, 0)]),
            machine_busy: 0,
            machine_total: 0,
            machine_cores: 4,
        };
        // Over one second: process ticks, ticks of each thread, machine busy and total ticks.
        let use_over_one_second = |process: u64, threads: [u64; 2], busy: u64| {
            CpuUse::between(
                &start,
                &Sample {
                    at: start.at + Duration::from_secs(1),
                    process,
                    threads: BTreeMap::from([(1, threads[0]), (2, threads[1])]),
                    machine_busy: busy,
                    machine_total: 4 * tick,
                    machine_cores: 4,
                },
            )
        };
        assert!(!use_over_one_second(tick, [tick / 2, tick / 2], 2 * tick).near_limit());
        assert!(use_over_one_second(4 * tick, [tick / 2, tick / 2], 2 * tick).near_limit());
        assert!(use_over_one_second(tick, [tick, 0], 2 * tick).near_limit());
        assert!(use_over_one_second(tick, [tick / 2, tick / 2], 4 * tick).near_limit());
    }
}
