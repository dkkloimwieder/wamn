use std::time::Duration;

use anyhow::Result;
use pg_walstream::CancellationToken;
use sqlx::PgConnection;
use tokio::time;
use wamn_cdc_reader::replication::ReplicationSource;
use wamn_event::reader::{ReplicationFrame, ReplicationInput, SessionFate};
use wamn_test_infrastructure::{containers::start_postgres, database};

const CAPTURE: &str = "capture_stop";
const WAIT: Duration = Duration::from_secs(15);

async fn slot_active(observer: &mut PgConnection) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT active FROM pg_replication_slots WHERE slot_name = $1")
            .bind(CAPTURE)
            .fetch_one(observer)
            .await?,
    )
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn a_disconnected_session_does_not_reacquire_the_replication_slot() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let postgres = start_postgres().await?;
    let mut admin = wamn_postgres::connect(postgres.admin_url()).await?;
    database::execute(
        &mut admin,
        "CREATE TABLE stop_source (id integer PRIMARY KEY);
         CREATE PUBLICATION capture_stop FOR TABLE stop_source;",
    )
    .await?;
    sqlx::query("SELECT pg_create_logical_replication_slot($1, 'pgoutput')")
        .bind(CAPTURE)
        .execute(&mut admin)
        .await?;
    let source = ReplicationSource::prepare(postgres.admin_url(), CAPTURE.into()).await?;
    let mut session = source
        .open(CancellationToken::new())
        .await
        .map_err(|failure| failure.source)?;
    let killed: bool = sqlx::query_scalar(
        "SELECT pg_terminate_backend(active_pid, 5000)
         FROM pg_replication_slots WHERE slot_name = $1",
    )
    .bind(CAPTURE)
    .fetch_one(&mut admin)
    .await?;
    assert!(killed);
    sqlx::query("INSERT INTO stop_source VALUES (1)")
        .execute(&mut admin)
        .await?;

    time::timeout(WAIT, async {
        loop {
            match session.next_frame().await {
                Ok(Some(ReplicationFrame::Keepalive { .. })) => {}
                Err(error) => {
                    assert_eq!(error.fate, SessionFate::Reopen);
                    break;
                }
                Ok(_) => panic!("the disconnected session must end before reading new WAL"),
            }
        }
    })
    .await?;
    let mut observer = database::observer(&postgres, "postgres").await?;
    assert!(!slot_active(&mut observer).await?);
    session.shutdown().await;
    Ok(())
}
