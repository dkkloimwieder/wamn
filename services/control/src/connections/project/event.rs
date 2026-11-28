//! Connection event reads and refusal recording for control routes.

use std::time::Duration;

use sqlx::{Connection as _, PgConnection};
use wamn_connection::project_connections::{ConnectionEvent, EventOutcome};

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct EventRow {
    pub(crate) id: String,
    pub(crate) generation: i64,
    pub(crate) principal_id: String,
    pub(crate) occurred_at: String,
    pub(crate) event_type: String,
    pub(crate) outcome: String,
}

/// Record a refusal after its transaction ends, keeping the original reply.
pub(crate) async fn record_refusal(
    event: &ConnectionEvent,
    database: &mut PgConnection,
    outcome: EventOutcome,
) {
    let result = tokio::time::timeout(Duration::from_secs(1), async {
        let mut tx = database.begin().await?;
        sqlx::raw_sql("SET LOCAL statement_timeout = '750ms'")
            .execute(&mut *tx)
            .await?;
        event.append(&mut tx, outcome).await?;
        tx.commit().await
    })
    .await;
    if !matches!(result, Ok(Ok(()))) {
        tracing::warn!(
            event_type = event.event_type.code(),
            outcome = outcome.code(),
            "connection event append failed"
        );
    }
}
