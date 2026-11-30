//! Device samples share the transaction that completes their operation claim.

use crate::store::{EdgeStore, now_ms};
use serde_json::Value;
use sqlx::Row as _;
use std::sync::Arc;
use tokio::sync::Notify;

/// One sample that awaits forwarding.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub sample_key: String,
    /// The `value` of the device operation's request element result.
    pub body: Value,
}

/// A refused sample that awaits an operator decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedSample {
    pub sample_key: String,
    pub captured_at: String,
    /// The error that ended forwarding for the sample.
    pub reason: String,
    pub attempts: u32,
}

/// The `sample` table of the run-state file.
#[derive(Debug, Clone)]
pub struct SampleStore {
    store: EdgeStore,
    /// Fired after each stored sample, so the forward wakes.
    stored: Arc<Notify>,
}

impl SampleStore {
    pub fn new(store: EdgeStore) -> Self {
        Self {
            store,
            stored: Arc::default(),
        }
    }

    pub(crate) fn notify_stored(&self) {
        self.stored.notify_one();
    }
    pub async fn wait_stored(&self) {
        self.stored.notified().await;
    }

    pub async fn pending_count(&self) -> anyhow::Result<u32> {
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM sample WHERE refused_at IS NULL")
                .fetch_one(self.store.pool())
                .await?,
        )
    }

    pub async fn pending(&self, limit: u32) -> anyhow::Result<Vec<Sample>> {
        sqlx::query(
            "SELECT sample_key, body FROM sample
             WHERE refused_at IS NULL ORDER BY id LIMIT ?",
        )
        .bind(limit)
        .fetch_all(self.store.pool())
        .await?
        .into_iter()
        .map(|row| {
            Ok(Sample {
                sample_key: row.try_get(0)?,
                body: serde_json::from_str(row.try_get(1)?)?,
            })
        })
        .collect()
    }

    pub async fn forwarded(&self, key: &str) -> anyhow::Result<()> {
        let removed = self.remove(key, false).await?;
        anyhow::ensure!(removed, "sample {key} is not pending");
        Ok(())
    }
    pub async fn refused(&self, key: &str, reason: &str) -> anyhow::Result<()> {
        let changed = sqlx::query(
            "UPDATE sample SET refused_at = ?, last_error = ?
             WHERE sample_key = ? AND refused_at IS NULL",
        )
        .bind(now_ms()?)
        .bind(reason)
        .bind(key)
        .execute(self.store.pool())
        .await?
        .rows_affected();
        anyhow::ensure!(changed == 1, "sample {key} is not pending");
        Ok(())
    }
    /// Count a retryable reply and refuse the sample if it reaches the limit.
    pub async fn retryable_failure(
        &self,
        key: &str,
        error: &str,
        limit: u32,
    ) -> anyhow::Result<bool> {
        sqlx::query_scalar(
            "UPDATE sample SET last_error = ?, attempts = attempts + 1,
                refused_at = CASE WHEN attempts + 1 >= ? THEN ? END
             WHERE sample_key = ? AND refused_at IS NULL
             RETURNING refused_at IS NOT NULL",
        )
        .bind(error)
        .bind(limit)
        .bind(now_ms()?)
        .bind(key)
        .fetch_all(self.store.pool())
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("sample {key} is not pending"))
    }
    pub async fn record_error(&self, key: &str, error: &str) -> anyhow::Result<()> {
        let changed = sqlx::query(
            "UPDATE sample SET last_error = ?
             WHERE sample_key = ? AND refused_at IS NULL",
        )
        .bind(error)
        .bind(key)
        .execute(self.store.pool())
        .await?
        .rows_affected();
        anyhow::ensure!(changed == 1, "sample {key} is not pending");
        Ok(())
    }
    pub async fn refused_samples(&self) -> anyhow::Result<Vec<RefusedSample>> {
        Ok(sqlx::query(
            "SELECT sample_key, captured_at, last_error, attempts FROM sample
             WHERE refused_at IS NOT NULL ORDER BY id",
        )
        .fetch_all(self.store.pool())
        .await?
        .into_iter()
        .map(|row| RefusedSample {
            sample_key: row.get(0),
            captured_at: row.get(1),
            reason: row.get(2),
            attempts: row.get(3),
        })
        .collect())
    }
    pub async fn resolve(&self, key: &str) -> anyhow::Result<()> {
        let removed = self.remove(key, true).await?;
        anyhow::ensure!(removed, "sample {key} is not refused and open");
        Ok(())
    }

    /// Delete the claim and its sample in one statement.
    async fn remove(&self, key: &str, refused: bool) -> anyhow::Result<bool> {
        let changed = sqlx::query(
            "DELETE FROM claim WHERE id = (
                 SELECT claim_id FROM sample WHERE sample_key = ? AND (refused_at IS NOT NULL) = ?
             )",
        )
        .bind(key)
        .bind(refused)
        .execute(self.store.pool())
        .await?
        .rows_affected();
        Ok(changed == 1)
    }
}

/// The evidence an operator used to close a refused sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorDecision {
    ExternalEvidence,
    CounterpartyConfirmation,
    OperatorJudgment,
}
impl OperatorDecision {
    pub(crate) const ALL: [Self; 3] = [
        Self::ExternalEvidence,
        Self::CounterpartyConfirmation,
        Self::OperatorJudgment,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExternalEvidence => "external-evidence",
            Self::CounterpartyConfirmation => "counterparty-confirmation",
            Self::OperatorJudgment => "operator-judgment",
        }
    }
}
impl std::fmt::Display for OperatorDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
impl std::str::FromStr for OperatorDecision {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> anyhow::Result<Self> {
        Self::ALL
            .into_iter()
            .find(|decision| decision.as_str() == value)
            .ok_or_else(|| anyhow::anyhow!("unknown sample operator decision: {value}"))
    }
}
