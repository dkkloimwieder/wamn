//! Sample capture headroom once per bound project, independently of request transactions.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use tokio::sync::{OnceCell, watch};
use tokio::time::{Instant, MissedTickBehavior};
use wamn_postgres::WamnPostgres;
use wamn_registry::{ProjectId, name};

use crate::OperationHost;

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    start_percent: u8,
    stop_percent: u8,
    interval_ms: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            start_percent: 50,
            stop_percent: 75,
            interval_ms: 1000,
        }
    }
}

const SAMPLE_TIMEOUT: Duration = Duration::from_secs(2);
const ALL: u32 = 10_000;

impl Settings {
    fn interval(self) -> Duration {
        Duration::from_millis(self.interval_ms.into())
    }

    fn share(self, status: Option<&str>, safe: Option<i64>, allowance: i64) -> u32 {
        match status {
            Some("lost") => return 0,
            Some("reserved" | "extended") => {}
            _ => return ALL,
        }
        if allowance < 0 {
            return 0;
        }
        let Some(safe) = safe.filter(|_| allowance > 0) else {
            return ALL;
        };
        let allowance = i128::from(allowance);
        let used = (allowance - i128::from(safe)) * 100;
        let start = allowance * i128::from(self.start_percent);
        let width = allowance * i128::from(self.stop_percent) - start;
        u32::try_from((used - start).clamp(0, width) * i128::from(ALL) / width)
            .expect("the share is bounded")
    }

    async fn sample(
        self,
        store: &WamnPostgres,
        project: &ProjectId,
        slot: &str,
    ) -> anyhow::Result<u32> {
        let (mut connection, _) = store.checkout_platform(project).await?;
        self.read(&mut connection, slot).await
    }

    async fn read(self, connection: &mut sqlx::PgConnection, slot: &str) -> anyhow::Result<u32> {
        let row = sqlx::query_as::<_, (Option<String>, Option<i64>, i64)>(
            "SELECT wal_status, safe_wal_size, pg_size_bytes(current_setting('max_slot_wal_keep_size'))
               FROM pg_replication_slots
              WHERE database = current_database() AND slot_name = $1",
        )
        .bind(slot)
        .fetch_optional(connection)
        .await?;
        Ok(row.map_or(0, |(status, safe, allowance)| {
            self.share(status.as_deref(), safe, allowance)
        }))
    }
}

#[derive(Default)]
pub(super) struct Throttle {
    settings: Settings,
    projects: HashMap<ProjectId, (String, OnceCell<Signal>)>,
    stopped: watch::Sender<bool>,
}

struct Signal {
    latest: watch::Receiver<(Instant, u32)>,
    balance: AtomicI64,
}

impl Signal {
    fn new(latest: watch::Receiver<(Instant, u32)>) -> Self {
        Self {
            latest,
            balance: AtomicI64::default(),
        }
    }

    fn refuses(&self, interval: Duration, writes: usize) -> bool {
        let (at, share) = *self.latest.borrow();
        if at.elapsed() >= stale_after(interval) || share == ALL {
            return true;
        }
        if share == 0 || writes == 0 {
            return false;
        }
        // A positive balance means we owe refusals. Carry the error of whole
        // batches forward in units of one ten-thousandth of a write.
        let count = i64::try_from(writes).expect("request fits in memory");
        let previous = self
            .balance
            .update(Ordering::Relaxed, Ordering::Relaxed, |balance| {
                let refused = if balance > 0 { ALL } else { 0 };
                balance + count * (i64::from(share) - i64::from(refused))
            });
        previous > 0
    }
}

fn capture_slot(database: &str) -> anyhow::Result<String> {
    let (key, instance) = name::project_database_identity(database)
        .ok_or_else(|| anyhow::anyhow!("invalid project database name for capture"))?;
    let triple = key.triple();
    Ok(name::cdc_object_name(
        &triple.org,
        &triple.project,
        &triple.env,
        &instance,
    ))
}

fn stale_after(interval: Duration) -> Duration {
    (interval * 3).max(SAMPLE_TIMEOUT)
}

// Database messages and error sources can contain values from the query.
fn sample_cause(error: &anyhow::Error) -> std::borrow::Cow<'_, str> {
    if let Some(checkout) = error.downcast_ref::<wamn_postgres::CheckoutError>() {
        return checkout.to_string().into();
    }
    match error.downcast_ref::<sqlx::Error>() {
        Some(sqlx::Error::Database(db)) => db.code().unwrap_or("database error".into()),
        Some(error) if wamn_postgres::connection_lost(error) => "connection unavailable".into(),
        Some(sqlx::Error::ColumnDecode { .. }) => "column decode failed".into(),
        _ => "capture query failed".into(),
    }
}

async fn monitor<F: Future<Output = anyhow::Result<u32>>>(
    project: &ProjectId,
    interval: Duration,
    sender: watch::Sender<(Instant, u32)>,
    mut sample: impl FnMut() -> F,
) {
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut failed = false;
    let mut stale = false;
    let log_stale = || {
        tracing::warn!(%project, stale = true, "Stale capture reading prevents all writes");
    };
    loop {
        let mut reading = std::pin::pin!(async {
            ticks.tick().await;
            tokio::time::timeout(SAMPLE_TIMEOUT, sample()).await
        });
        let expires = sender.borrow().0 + stale_after(interval);
        let result = tokio::select! {
            biased;
            () = sender.closed() => break,
            () = tokio::time::sleep_until(expires), if !stale => {
                stale = true;
                log_stale();
                reading.await
            }
            result = &mut reading => result,
        };
        let cause = match &result {
            Ok(Ok(share)) => {
                let now = Instant::now();
                // The reading can expire before Tokio wakes the timer.
                if !stale && now >= expires {
                    stale = true;
                    log_stale();
                }
                sender.send_replace((now, *share));
                if failed {
                    failed = false;
                    tracing::info!(%project, failed, "Capture readings resumed");
                }
                if stale {
                    stale = false;
                    tracing::info!(%project, stale, "The stale capture restriction ended");
                }
                continue;
            }
            _ if failed => continue,
            Ok(Err(error)) => sample_cause(error),
            Err(_) => "timeout".into(),
        };
        failed = true;
        tracing::warn!(%project, failed, %cause, "Capture reading failed");
    }
}

impl OperationHost {
    /// Install one sampler per project. Start it after the host binds the database login.
    pub fn with_capture_throttle<'a>(
        mut self,
        settings: Settings,
        databases: impl IntoIterator<Item = (&'a ProjectId, &'a str)>,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            settings.interval_ms > 0
                && settings.start_percent < settings.stop_percent
                && settings.stop_percent <= 100,
            "invalid capture throttle settings"
        );
        let mut projects = HashMap::new();
        for (id, database) in databases {
            projects.insert(id.clone(), (capture_slot(database)?, OnceCell::new()));
        }
        self.capture = Throttle {
            settings,
            projects,
            stopped: watch::Sender::default(),
        };
        Ok(self)
    }

    /// Start the sampler of `project` and wait for its first reading.
    pub async fn monitor_capture(&self, project: &ProjectId) {
        let Some((slot, cell)) = self.capture.projects.get(project) else {
            return;
        };
        cell.get_or_init(|| async {
            let settings = self.capture.settings;
            let interval = settings.interval();
            let store = Arc::clone(&self.store);
            let project = project.clone();
            let slot = slot.clone();
            let (sender, mut latest) = watch::channel((Instant::now(), ALL));
            let mut stopped = self.capture.stopped.subscribe();
            tokio::spawn(async move {
                let readings = monitor(&project, interval, sender, || {
                    settings.sample(&store, &project, &slot)
                });
                tokio::select! {
                    biased;
                    _ = stopped.wait_for(|stopped| *stopped) => {}
                    () = readings => {}
                }
            });
            // Give the first sample the same time limit at bind time. Requests never wait.
            let _ = tokio::time::timeout(SAMPLE_TIMEOUT, latest.changed()).await;
            Signal::new(latest)
        })
        .await;
    }

    /// End all samplers, including a reading in progress, and let no new sampler run.
    ///
    /// The last reading expires, and then the host refuses all writes.
    pub fn stop_capture_samplers(&self) {
        self.capture.stopped.send_replace(true);
    }

    /// Return the retry delay in milliseconds when this write must wait for capture.
    pub fn capture_retry_ms(&self, project: &ProjectId) -> Option<u64> {
        self.capture_batch_retry_ms(project, 1)
    }

    pub(super) fn capture_batch_retry_ms(&self, project: &ProjectId, writes: usize) -> Option<u64> {
        let settings = self.capture.settings;
        let (_, cell) = self.capture.projects.get(project)?;
        cell.get()?
            .refuses(settings.interval(), writes)
            .then_some(settings.interval_ms.into())
    }
}

#[cfg(test)]
impl Throttle {
    pub(super) fn stale(project: ProjectId) -> Self {
        let settings = Settings::default();
        let (_, latest) = watch::channel((Instant::now() - stale_after(settings.interval()), 0));
        let signal = Signal::new(latest);
        Self {
            settings,
            projects: [(project, (String::new(), OnceCell::new_with(Some(signal))))].into(),
            stopped: watch::Sender::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    enum Scenario {
        Failure,
        Timeout,
        LateSuccess,
    }

    async fn sampler_log(scenario: Scenario) -> String {
        use std::sync::Mutex;
        use tracing_subscriber::fmt::MakeWriter;

        struct Logs(Arc<Mutex<Vec<u8>>>);
        impl<'a> MakeWriter<'a> for Logs {
            type Writer = <Mutex<Vec<u8>> as MakeWriter<'a>>::Writer;

            fn make_writer(&'a self) -> Self::Writer {
                self.0.make_writer()
            }
        }

        let logs = Arc::default();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(Logs(Arc::clone(&logs)))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let interval = Settings::default().interval();
        let project = "billing".parse().unwrap();
        let mut at = Instant::now();
        if matches!(scenario, Scenario::LateSuccess) {
            // Expire the previous reading between millisecond timer ticks.
            at = at + Duration::from_micros(10_500) - stale_after(interval);
        }
        let (sender, latest) = watch::channel((at, 0));
        let signal = &Signal::new(latest);
        let mut tick = 0;
        let sample = || {
            tick += 1;
            async move {
                match (scenario, tick) {
                    (Scenario::LateSuccess, 1) => {
                        let expires = at + stale_after(interval);
                        tokio::time::advance(expires - Instant::now()).await;
                        assert!(signal.refuses(interval, 1));
                        Ok(0)
                    }
                    (Scenario::Timeout, 2..=5) => std::future::pending().await,
                    (Scenario::Failure, 2..=5) => {
                        Err(sqlx::Error::Protocol("private detail".into()).into())
                    }
                    _ => Ok(0),
                }
            }
        };
        tokio::select! {
            () = monitor(&project, interval, sender, sample) => unreachable!(),
            () = tokio::time::sleep(interval * 15) => {}
        }
        let bytes = std::mem::take(&mut *logs.lock().unwrap());
        String::from_utf8(bytes).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn logs_reading_failure_and_recovery_once() {
        let log = sampler_log(Scenario::Failure).await;
        assert_eq!(log.matches("failed=true").count(), 1);
        assert_eq!(log.matches("cause=").count(), 1);
        assert_eq!(log.matches("failed=false").count(), 1);
        assert!(log.lines().all(|line| line.contains("project=billing")));
        assert!(!log.contains("private detail"));
    }

    #[tokio::test(start_paused = true)]
    async fn logs_timeout_and_stale_refusal_transitions_once() {
        let log = sampler_log(Scenario::Timeout).await;
        assert_eq!(log.matches("cause=timeout").count(), 1);
        assert_eq!(log.matches("stale=true").count(), 1);
        assert_eq!(log.matches("stale=false").count(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn logs_stale_refusal_when_success_precedes_timer_wakeup() {
        let log = sampler_log(Scenario::LateSuccess).await;
        assert_eq!(log.matches("stale=true").count(), 1);
        assert_eq!(log.matches("stale=false").count(), 1);
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn no_slot_allows_writes() -> anyhow::Result<()> {
        use wamn_test_infrastructure::database;
        let db = database::project().await?;
        let mut admin = db.admin().await?;
        let slot = capture_slot(&db.database)?;
        sqlx::query("SELECT pg_drop_replication_slot($1)")
            .bind(&slot)
            .execute(&mut admin)
            .await?;
        let project = name::project_database_key(&db.database)
            .unwrap()
            .triple()
            .project;
        let mut provider = wamn_postgres::StaticCredentialProvider::default();
        provider.insert(
            project.clone(),
            wamn_postgres::ProjectConfig {
                credentials: wamn_postgres::ClassCredentials::default().with_class(
                    wamn_identity_protocol::AuthorityClass::Platform,
                    db.login_url(wamn_role::PLATFORM_LOGIN)?,
                ),
                guest_pool_max_size: 1,
                platform_pool_max_size: 1,
                wait_timeout_ms: 5000,
                statement_timeout_ms: 5000,
            },
        );
        let store = Arc::new(WamnPostgres::with_provider(Arc::new(provider)));
        let authorization = Arc::new(wamn_authentication::authorization::Authorization::new(
            Arc::clone(&store),
        ));
        let host = OperationHost::new(store, authorization, 4096, Arc::default())
            .with_capture_throttle(
                Settings {
                    interval_ms: 1,
                    ..Settings::default()
                },
                [(&project, db.database.as_str())],
            )?;
        host.monitor_capture(&project).await;
        assert_eq!(host.capture_retry_ms(&project), None);
        Ok(())
    }

    #[test]
    fn refusal_share_increases_between_the_configured_lines() {
        let settings = Settings {
            start_percent: 40,
            stop_percent: 80,
            interval_ms: 250,
        };
        for (used, refused) in [
            (0, 0),
            (40, 0),
            (50, 25),
            (60, 50),
            (70, 75),
            (80, 100),
            (99, 100),
        ] {
            let share = settings.share(Some("reserved"), Some(100 - used), 100);
            let (_, latest) = watch::channel((Instant::now(), share));
            let signal = Signal::new(latest);
            assert_eq!(
                (0..100)
                    .filter(|_| signal.refuses(settings.interval(), 1))
                    .count(),
                refused
            );
        }
        assert_eq!(settings.share(Some("extended"), Some(40), 100), ALL / 2);
        assert_eq!(settings.share(Some("reserved"), None, -1), 0);
        assert_eq!(settings.share(Some("lost"), None, 100), 0);
        assert_eq!(settings.share(Some("unreserved"), Some(90), 100), ALL);
    }

    #[test]
    fn mixed_batches_refuse_half_the_writes_at_half_share() {
        let (_, latest) = watch::channel((Instant::now(), ALL / 2));
        let signal = Signal::new(latest);
        let refused: usize = [100, 1]
            .into_iter()
            .cycle()
            .take(200)
            .filter(|&writes| signal.refuses(Settings::default().interval(), writes))
            .sum();
        assert_eq!(refused, 5050);
    }

    #[tokio::test(start_paused = true)]
    async fn short_intervals_allow_time_for_the_next_sample() {
        let interval = Duration::from_millis(1);
        let (_, latest) = watch::channel((Instant::now(), 0));
        let signal = Signal::new(latest);
        tokio::time::advance(Duration::from_millis(50)).await;
        assert!(!signal.refuses(interval, 1));
        tokio::time::advance(SAMPLE_TIMEOUT).await;
        assert!(signal.refuses(interval, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn sample_expires_after_three_intervals_and_recovers() {
        let interval = Settings::default().interval();
        let (sender, latest) = watch::channel((Instant::now(), 0));
        let signal = Signal::new(latest);
        tokio::time::advance(interval * 2).await;
        assert!(!signal.refuses(interval, 1));
        tokio::time::advance(interval).await;
        assert!(signal.refuses(interval, 1));
        sender.send_replace((Instant::now(), 0));
        assert!(!signal.refuses(interval, 1));
    }
}
