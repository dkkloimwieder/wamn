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
        if at.elapsed() >= (interval * 3).max(SAMPLE_TIMEOUT) || share == ALL {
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
        self.capture = Throttle { settings, projects };
        Ok(self)
    }

    pub(super) async fn monitor_capture(&self, project: &ProjectId) {
        let Some((slot, cell)) = self.capture.projects.get(project) else {
            return;
        };
        cell.get_or_init(|| async {
            let settings = self.capture.settings;
            let interval = settings.interval();
            let store = Arc::clone(&self.store);
            let project = project.clone();
            let slot = slot.clone();
            let mut ticks = tokio::time::interval(interval);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let (sender, mut latest) = watch::channel((Instant::now(), ALL));
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        () = sender.closed() => break,
                        _ = ticks.tick() => {}
                    }
                    if let Ok(Ok(share)) = tokio::time::timeout(
                        SAMPLE_TIMEOUT,
                        settings.sample(&store, &project, &slot),
                    )
                    .await
                    {
                        sender.send_replace((Instant::now(), share));
                    }
                }
            });
            // Give the first sample the same time limit at bind time. Requests never wait.
            let _ = tokio::time::timeout(SAMPLE_TIMEOUT, latest.changed()).await;
            Signal::new(latest)
        })
        .await;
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
        let (_, latest) = watch::channel((Instant::now() - settings.interval() * 3, 0));
        let signal = Signal::new(latest);
        Self {
            settings,
            projects: [(project, (String::new(), OnceCell::new_with(Some(signal))))].into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
