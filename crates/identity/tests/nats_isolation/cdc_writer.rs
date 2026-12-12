//! Change capture with the production PostgreSQL and NATS configurations.

use std::sync::Arc;

use async_nats::ConnectOptions;
use bytes::Bytes;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use wamn_event::reader::{
    MAX_BATCH_EVENTS, ReplayCheck, ReplayPrefix, ReplicationFrame, ReplicationInput as _,
    drain_checked,
};
use wamn_event::{CdcIdentity, Envelope as Event, msg_id, subject};

use super::*;

struct Capture {
    platform: Platform,
    options: ConnectOptions,
    url: String,
    stream: jetstream::stream::Stream,
    source: Arc<ReplicationSource>,
    config: ReaderConfig,
    admin: PgConnection,
    observer: PgConnection,
}

impl Capture {
    async fn new(cluster: bool) -> Result<Self> {
        let platform = platform_with_nats(cluster).await?;
        register_projects(&platform).await?;
        platform.publish("dev", Some(2)).await?;
        let target = Triple::new(ORG.parse()?, "dev".parse()?, "billing".parse()?);
        let (_, admin) = platform.env_user("dev").await?;
        let js = jetstream::new(platform.connect(&admin).await?);
        let config = source_stream_config(&target, platform.bootstrap.authority.nats_members());
        let stream = create_source_stream(&js, &config, cluster).await?;

        let request = SignUser {
            purpose: UserPurpose::Cdc {
                project: target.project.clone(),
            },
            ..recovery("dev", "billing")?
        };
        let inbox = "_INBOX_cdc-writer-test";
        let (_, permissions) = env_permissions(&request, inbox);
        let (_, credentials) = platform
            .sign_user("dev", name::ENV_WORKER_ACCOUNT, request, &permissions, None)
            .await?;
        let url = platform.nats.url().to_owned();
        let options = platform
            .nats
            .connect_options()
            .credentials(&credentials)?
            .custom_inbox_prefix(inbox)
            .ignore_discovered_servers();

        let postgres = &platform.system.postgres;
        let mut admin = wamn_postgres::connect(postgres.admin_url()).await?;
        database::execute(&mut admin, "
            ALTER ROLE postgres SET wal_sender_timeout = '4s';
            CREATE TABLE retry_source (id integer PRIMARY KEY);
            CREATE TABLE wamn_entity (relation_oid oid PRIMARY KEY, package_id text, entity_id text);
            CREATE TABLE wamn_cdc_exclusion (relation_oid oid PRIMARY KEY, package_id text, relation_id text);
            INSERT INTO wamn_entity VALUES ('retry_source'::regclass, 'billing', 'invoice');
            CREATE PUBLICATION cdc_retry_test FOR TABLE retry_source;
        ").await?;
        sqlx::query("SELECT pg_create_logical_replication_slot($1, 'pgoutput')")
            .bind(RETRY_CAPTURE)
            .execute(&mut admin)
            .await?;
        let source =
            Arc::new(ReplicationSource::prepare(postgres.admin_url(), RETRY_CAPTURE.into()).await?);
        let observer = database::observer(postgres, "postgres").await?;
        Ok(Self {
            platform,
            options,
            url,
            stream,
            source,
            config: ReaderConfig {
                target,
                stall_threshold: WAIT,
            },
            admin,
            observer,
        })
    }

    async fn publisher(&self, url: &str) -> Result<JetStreamPublisher> {
        Ok(JetStreamPublisher::new(
            self.options.clone().connect(url).await?,
            self.stream.cached_info().config.name.clone(),
        ))
    }

    async fn writer(
        &self,
        publisher: &JetStreamPublisher,
    ) -> Result<(ReplicationSession<'_>, JetStreamPublisher)> {
        let candidate = publisher.writer_candidate(&self.config.target).await?;
        let session = self
            .source
            .open(CancellationToken::new())
            .await
            .map_err(|error| error.source)?;
        let writer = publisher
            .claim_writer(&self.config.target, candidate)
            .await?;
        Ok((session, writer))
    }

    async fn insert(&mut self, count: i32) -> Result<()> {
        sqlx::query("INSERT INTO retry_source SELECT generate_series(1, $1)")
            .bind(count)
            .execute(&mut self.admin)
            .await?;
        Ok(())
    }
}

async fn kill_sender(admin: &mut PgConnection) -> Result<()> {
    let killed: bool = sqlx::query_scalar(
        "SELECT pg_terminate_backend(active_pid, 5000) FROM pg_replication_slots WHERE slot_name = $1",
    )
    .bind(RETRY_CAPTURE)
    .fetch_one(admin)
    .await?;
    ensure!(killed, "terminate the test replication connection");
    Ok(())
}

async fn ready(ready: &AtomicBool) {
    while !ready.load(Ordering::Relaxed) {
        sleep(Duration::from_millis(10)).await;
    }
}

async fn confirmed(observer: &mut PgConnection) -> Result<String> {
    Ok(sqlx::query_scalar(
        "SELECT confirmed_flush_lsn::text FROM pg_replication_slots WHERE slot_name = $1",
    )
    .bind(RETRY_CAPTURE)
    .fetch_one(observer)
    .await?)
}

async fn wait_for_gap(stream: &jetstream::stream::Stream, target: &Triple) -> Result<()> {
    let writer = name::capture_writer_subject(&target.org, &target.project, &target.env);
    loop {
        match stream.get_last_raw_message_by_subject(&writer).await {
            Ok(message) if message.payload.as_ref() == b"gap" => return Ok(()),
            Ok(_) => {}
            Err(error)
                if error.kind() == jetstream::stream::RawMessageErrorKind::NoMessageFound => {}
            Err(error) => return Err(error.into()),
        }
        sleep(Duration::from_millis(20)).await;
    }
}

async fn store_legacy_events(
    publisher: &JetStreamPublisher,
    target: &Triple,
    input: &ReplicationSession<'_>,
    positions: [u64; 2],
) -> Result<()> {
    let mut tail = publisher.last_sequence().await?;
    for commit_lsn in positions {
        let (system_id, timeline) = input.origin(commit_lsn);
        let event = Event {
            op: wamn_event::Op::Insert,
            old: None,
            new: None,
            unavailable: vec![],
            package_id: "billing".parse()?,
            entity: "invoice".into(),
            table: "retry_source".into(),
            identity: CdcIdentity {
                system_id,
                timeline,
                commit_lsn,
                row_ordinal: 0,
            },
            txid: 1,
            commit_ts: std::time::SystemTime::now().into(),
            causation: None,
        };
        let subject = subject(
            &target.org,
            &target.project,
            &target.env,
            &event.entity,
            event.op,
        );
        let id = msg_id(&target.project, &target.env, &event.identity);
        let body = Bytes::from(serde_json::to_vec(&SourceEvent::Cdc(event))?);
        let ack = publisher.send(&subject, &id, &body, tail, None).await?;
        tail = publisher.settle(ack).await?.sequence;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn adjacent_commits_replay_the_event_at_the_first_commits_end() -> Result<()> {
    let capture = Box::pin(Capture::new(false)).await?;
    let publisher = capture.publisher(&capture.url).await?;
    let mut input = capture
        .source
        .open(CancellationToken::new())
        .await
        .map_err(|error| error.source)?;
    let confirmed_end = input.confirmed_position();
    let target = &capture.config.target;
    // The second commit record starts at the first commit record's end.
    store_legacy_events(
        &publisher,
        target,
        &input,
        [confirmed_end - 32, confirmed_end],
    )
    .await?;
    let candidate = publisher.writer_candidate(target).await?;
    let writer = publisher.claim_writer(target, candidate).await?;
    let events = writer
        .replay_prefix(target, confirmed_end, |position| input.origin(position))
        .await?;
    assert!(
        events
            .events
            .iter()
            .map(|event| event.identity.commit_lsn)
            .eq([confirmed_end])
    );
    input.shutdown().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn an_older_legacy_event_cannot_hide_an_unconfirmed_event() -> Result<()> {
    let mut capture = Box::pin(Capture::new(false)).await?;
    let publisher = capture.publisher(&capture.url).await?;
    let mut input = capture
        .source
        .open(CancellationToken::new())
        .await
        .map_err(|error| error.source)?;
    let position = input.confirmed_position();
    let target = &capture.config.target;
    store_legacy_events(&publisher, target, &input, [position, position - 32]).await?;
    input.shutdown().await;
    drop(input);
    let before = confirmed(&mut capture.observer).await?;
    let stop = CancellationToken::new();
    let reading = AtomicBool::new(false);
    let run = Box::pin(wamn_cdc_reader::run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &reading,
    ));
    let observe = async {
        wait_for_gap(&capture.stream, &capture.config.target).await?;
        assert_eq!(confirmed(&mut capture.observer).await?, before);
        assert!(!reading.load(Ordering::Relaxed));
        stop.cancel();
        Ok::<(), anyhow::Error>(())
    };
    timeout(WAIT, async { tokio::try_join!(run, observe) }).await??;
    Ok(())
}

pub(super) async fn cdc_drain_preserves_order(cluster: bool) -> Result<()> {
    let mut capture = Box::pin(Capture::new(cluster)).await?;
    let publisher = capture.publisher(&capture.url).await?;
    let batches = [MAX_BATCH_EVENTS, MAX_BATCH_EVENTS, 1];
    let rows = batches.iter().sum::<usize>();
    capture.insert(rows.try_into()?).await?;
    let before = confirmed(&mut capture.observer).await?;
    let (mut input, writer) = capture.writer(&publisher).await?;
    let claim = writer.writer_sequence();
    let interrupted_tail = claim + (rows + batches.len()) as u64;
    let final_batch_base = interrupted_tail - (batches[2] as u64 + 1);
    let stored = tokio::sync::Notify::new();
    let faults = PublishFaults {
        broker: &writer,
        refuse_once: AtomicBool::new(true),
        crash_after_sequence: Some((final_batch_base, &stored)),
    };
    let verified = AtomicBool::new(false);
    timeout(WAIT, async {
        tokio::select! {
            () = stored.notified() => Ok(()),
            outcome = drain_checked(
                &mut input, &capture.config, &faults, &|| false,
                &async |delay| { sleep(delay).await; false }, std::future::pending(),
                ReplayCheck {
                    writer_sequence: claim,
                    prefix: ReplayPrefix::default(),
                    deadline: tokio::time::Instant::now() + WAIT,
                    verified: &verified,
                },
            ) => {
                outcome.result.map_err(|error| error.source)?;
                anyhow::bail!("reader ended before JetStream stored the final batch");
            }
        }
    })
    .await??;
    input.shutdown().await;
    drop(input);

    assert!(!faults.refuse_once.load(Ordering::Relaxed));
    assert_eq!(publisher.last_sequence().await?, interrupted_tail);
    assert_eq!(confirmed(&mut capture.observer).await?, before);
    let commit = commit_position(&capture.stream, interrupted_tail - 1).await?;
    sqlx::query("INSERT INTO retry_source VALUES ($1)")
        .bind(i32::try_from(rows + 1)?)
        .execute(&mut capture.admin)
        .await?;

    let stop = CancellationToken::new();
    let reading = AtomicBool::new(false);
    let replacement = Box::pin(wamn_cdc_reader::run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &reading,
    ));
    let scenario = async {
        ready(&reading).await;
        while !commit_confirmed(&mut capture.observer, &commit).await? {
            sleep(Duration::from_millis(20)).await;
        }
        let last = interrupted_tail + 3;
        while publisher.last_sequence().await? < last {
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(publisher.last_sequence().await?, last);
        let follow_up = commit_position(&capture.stream, last - 1).await?;
        while !commit_confirmed(&mut capture.observer, &follow_up).await? {
            sleep(Duration::from_millis(20)).await;
        }
        let mut base = claim;
        let sequences = batches.into_iter().flat_map(|count| {
            let start = base + 1;
            base = start + count as u64;
            start..base
        });
        for (ordinal, sequence) in sequences.enumerate() {
            let message = capture.stream.get_raw_message(sequence).await?;
            let SourceEvent::Cdc(event) = SourceEvent::decode(&message.payload)?;
            assert_eq!(event.identity.row_ordinal, u64::try_from(ordinal)?);
        }
        let message = capture.stream.get_raw_message(last - 1).await?;
        let SourceEvent::Cdc(event) = SourceEvent::decode(&message.payload)?;
        assert_eq!(event.identity.row_ordinal, 0);
        stop.cancel();
        Ok::<(), anyhow::Error>(())
    };
    timeout(WAIT, async { tokio::try_join!(replacement, scenario) }).await??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn oversized_retained_replay_reports_gap_without_confirming() -> Result<()> {
    let mut capture = Box::pin(Capture::new(false)).await?;
    let publisher = capture.publisher(&capture.url).await?;
    let before = confirmed(&mut capture.observer).await?;
    // Three full batches exceed the restart scan even without control records.
    let batches = 3;
    capture
        .insert(i32::try_from(batches * MAX_BATCH_EVENTS)?)
        .await?;
    let (mut input, writer) = capture.writer(&publisher).await?;
    let claim = writer.writer_sequence();
    let batch_size = MAX_BATCH_EVENTS as u64 + 1;
    let stored = tokio::sync::Notify::new();
    let interrupted = PublishFaults {
        broker: &writer,
        refuse_once: AtomicBool::new(false),
        crash_after_sequence: Some((claim + (batches as u64 - 1) * batch_size, &stored)),
    };
    let verified = AtomicBool::new(false);
    let check = ReplayCheck {
        writer_sequence: claim,
        prefix: ReplayPrefix::default(),
        deadline: tokio::time::Instant::now() + WAIT,
        verified: &verified,
    };
    timeout(WAIT, async {
        tokio::select! {
            () = stored.notified() => Ok(()),
            outcome = drain_checked(
                &mut input, &capture.config, &interrupted, &|| false,
                &async |delay| { sleep(delay).await; false }, std::future::pending(), check,
            ) => {
                outcome.result.map_err(|error| error.source)?;
                anyhow::bail!("reader ended before JetStream stored the replay");
            }
        }
    })
    .await??;
    input.shutdown().await;
    drop(input);
    let interrupted_tail = publisher.last_sequence().await?;
    assert_eq!(confirmed(&mut capture.observer).await?, before);
    let stop = CancellationToken::new();
    let reading = AtomicBool::new(false);
    let run = Box::pin(wamn_cdc_reader::run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &reading,
    ));
    let observe = async {
        let target = &capture.config.target;
        wait_for_gap(&capture.stream, target).await?;
        let gap = capture
            .stream
            .get_last_raw_message_by_subject(&name::capture_writer_subject(
                &target.org,
                &target.project,
                &target.env,
            ))
            .await?;
        // The replacement can append its claim and gap record only.
        assert_eq!(gap.sequence, interrupted_tail + 2);
        assert_eq!(confirmed(&mut capture.observer).await?, before);
        assert!(!reading.load(Ordering::Relaxed));
        stop.cancel();
        Ok::<(), anyhow::Error>(())
    };
    timeout(WAIT, async { tokio::try_join!(run, observe) }).await??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn retention_preserves_the_latest_claim_and_open_gap() -> Result<()> {
    let mut capture = Box::pin(Capture::new(false)).await?;
    let (_, admin) = capture.platform.env_user("dev").await?;
    let js = jetstream::new(capture.platform.connect(&admin).await?);
    let mut config = capture.stream.cached_info().config.clone();
    config.max_age = Duration::from_secs(1);
    config.duplicate_window = config.max_age;
    config.max_bytes = 4096;
    js.update_stream(config).await?;
    let publisher = capture.publisher(&capture.url).await?;
    capture.insert(32).await?;
    let (mut input, writer) = capture.writer(&publisher).await?;
    let claim = writer.writer_sequence();
    let target = &capture.config.target;
    let control = name::capture_writer_subject(&target.org, &target.project, &target.env);
    let stop = CancellationToken::new();
    let reading = AtomicBool::new(false);
    let stopping = || stop.is_cancelled();
    let retry = async |delay| {
        sleep(delay).await;
        false
    };
    let read = Box::pin(drain_checked(
        &mut input,
        &capture.config,
        &writer,
        &stopping,
        &retry,
        stop.cancelled(),
        ReplayCheck {
            writer_sequence: claim,
            prefix: ReplayPrefix::default(),
            deadline: tokio::time::Instant::now() + WAIT,
            verified: &reading,
        },
    ));
    let observe = async {
        let mut stream = capture.stream.clone();
        while publisher.last_sequence().await? == claim {
            sleep(Duration::from_millis(20)).await;
        }
        let current = stream
            .get_last_raw_message_by_subject(&control)
            .await?
            .sequence;
        assert!(stream.info().await?.state.first_sequence > claim);
        while stream.info().await?.state.messages != 1 {
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            stream
                .get_last_raw_message_by_subject(&control)
                .await?
                .sequence,
            current
        );
        assert_eq!(writer.last_sequence().await?, current);
        writer.report_gap().await?;
        stop.cancel();
        Ok::<_, anyhow::Error>(())
    };
    let ((), outcome) = timeout(WAIT, async {
        tokio::try_join!(observe, async { Ok(read.await) })
    })
    .await??;
    outcome.result.map_err(|error| error.source)?;
    input.shutdown().await;
    drop(input);
    sleep(Duration::from_secs(2)).await;
    let gap = capture
        .stream
        .get_last_raw_message_by_subject(&control)
        .await?;
    assert_eq!(gap.payload.as_ref(), b"gap");
    let candidate = publisher.writer_candidate(target).await?;
    assert!(candidate.has_gap());
    assert!(publisher.claim_writer(target, candidate).await.is_err());
    assert_eq!(
        capture
            .stream
            .get_last_raw_message_by_subject(&control)
            .await?
            .sequence,
        gap.sequence
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn an_old_reader_cannot_publish_using_the_replacements_tail() -> Result<()> {
    let mut capture = Box::pin(Capture::new(true)).await?;
    let publisher = capture.publisher(&capture.url).await?;
    let candidate = publisher.writer_candidate(&capture.config.target).await?;
    let mut old_session = capture
        .source
        .open(CancellationToken::new())
        .await
        .map_err(|error| error.source)?;
    let old = publisher
        .claim_writer(&capture.config.target, candidate)
        .await?;
    // Leave the PostgreSQL consumer idle beyond the configured sender timeout.
    sleep(Duration::from_secs(5)).await;
    let active: bool =
        sqlx::query_scalar("SELECT active FROM pg_replication_slots WHERE slot_name = $1")
            .bind(RETRY_CAPTURE)
            .fetch_one(&mut capture.observer)
            .await?;
    assert!(active);
    kill_sender(&mut capture.admin).await?;
    old_session.shutdown().await;
    drop(old_session);
    capture.insert(1).await?;

    let stop = CancellationToken::new();
    let reading = AtomicBool::new(false);
    let replacement = Box::pin(wamn_cdc_reader::run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &reading,
    ));
    let scenario = async {
        ready(&reading).await;
        let target = &capture.config.target;
        let subject = subject(
            &target.org,
            &target.project,
            &target.env,
            "invoice",
            wamn_event::Op::Insert,
        );
        // The successor publishes before the old writer tries the current sequence.
        let stored_event = loop {
            match capture
                .stream
                .get_last_raw_message_by_subject(&subject)
                .await
            {
                Ok(message) => break message.sequence,
                Err(error)
                    if error.kind() == jetstream::stream::RawMessageErrorKind::NoMessageFound =>
                {
                    sleep(Duration::from_millis(20)).await;
                }
                Err(error) => return Err(error.into()),
            }
        };
        let tail = loop {
            let sequence = publisher.last_sequence().await?;
            if sequence > stored_event {
                break sequence;
            }
            sleep(Duration::from_millis(20)).await;
        };
        let refusal = old
            .publish_batch(
                &[PreparedEvent {
                    subject,
                    id: "refused-old-reader".into(),
                    payload: Bytes::new(),
                    identity: CdcIdentity {
                        system_id: 0,
                        timeline: 0,
                        commit_lsn: 0,
                        row_ordinal: 0,
                    },
                }],
                tail,
            )
            .await
            .unwrap_err();
        assert!(old.is_sequence_error(&refusal));
        assert_eq!(publisher.last_sequence().await?, tail);
        stop.cancel();
        Ok::<(), anyhow::Error>(())
    };
    timeout(WAIT, async { tokio::try_join!(replacement, scenario) }).await??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_replacement_stops_before_the_old_reader_can_report_a_gap() -> Result<()> {
    let mut capture = Box::pin(Capture::new(false)).await?;
    let publisher = capture.publisher(&capture.url).await?;
    let candidate = publisher.writer_candidate(&capture.config.target).await?;
    let mut old_session = capture
        .source
        .open(CancellationToken::new())
        .await
        .map_err(|error| error.source)?;
    let old = publisher
        .claim_writer(&capture.config.target, candidate)
        .await?;
    let target = &capture.config.target;
    let subject = subject(
        &target.org,
        &target.project,
        &target.env,
        "invoice",
        wamn_event::Op::Insert,
    );
    let commit_lsn = old_session.confirmed_position();
    let (system_id, timeline) = old_session.origin(commit_lsn);
    let damaged = old
        .publish_batch(
            &[PreparedEvent {
                subject: subject.clone(),
                id: "invalid-envelope".into(),
                payload: Bytes::new(),
                identity: CdcIdentity {
                    system_id,
                    timeline,
                    commit_lsn,
                    row_ordinal: 0,
                },
            }],
            old.writer_sequence(),
        )
        .await?;
    kill_sender(&mut capture.admin).await?;
    old_session.shutdown().await;
    drop(old_session);
    let before = confirmed(&mut capture.observer).await?;
    capture.insert(1).await?;

    let stop = CancellationToken::new();
    let reading = AtomicBool::new(false);
    let replacement = Box::pin(wamn_cdc_reader::run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &reading,
    ));
    let scenario = async {
        wait_for_gap(&capture.stream, &capture.config.target).await?;
        assert!(!reading.load(Ordering::Relaxed));
        assert_eq!(confirmed(&mut capture.observer).await?, before);
        assert_eq!(
            capture
                .stream
                .get_last_raw_message_by_subject(&subject)
                .await?
                .sequence,
            damaged - 1
        );
        assert!(old.report_gap().await.is_err());
        stop.cancel();
        Ok::<(), anyhow::Error>(())
    };
    timeout(WAIT, async { tokio::try_join!(replacement, scenario) }).await??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_failed_wal_check_holds_the_replication_position() -> Result<()> {
    let mut capture = Box::pin(Capture::new(false)).await?;
    capture.insert(1).await?;
    let publisher = capture.publisher(&capture.url).await?;
    let (mut input, writer) = capture.writer(&publisher).await?;
    let begin = timeout(WAIT, async {
        loop {
            match input.next_frame().await.map_err(|e| e.source)? {
                Some(ReplicationFrame::Begin {
                    commit_lsn,
                    txid,
                    commit_ts,
                }) => return Ok((commit_lsn, txid, commit_ts)),
                Some(ReplicationFrame::Keepalive { .. }) => {}
                _ => anyhow::bail!("expected a transaction"),
            }
        }
    })
    .await??;
    let (commit_lsn, txid, commit_ts) = begin;
    let (system_id, timeline) = input.origin(commit_lsn);
    let event = Event {
        op: wamn_event::Op::Insert,
        old: None,
        new: None,
        unavailable: vec![],
        package_id: "billing".parse()?,
        entity: "invoice".into(),
        table: "retry_source".into(),
        identity: CdcIdentity {
            system_id,
            timeline,
            commit_lsn,
            row_ordinal: 1,
        },
        txid,
        commit_ts,
        causation: None,
    };
    let target = &capture.config.target;
    let subject = subject(
        &target.org,
        &target.project,
        &target.env,
        &event.entity,
        event.op,
    );
    let id = msg_id(&target.project, &target.env, &event.identity);
    let identity = event.identity;
    let payload = Bytes::from(serde_json::to_vec(&SourceEvent::Cdc(event))?);
    writer
        .publish_batch(
            &[PreparedEvent {
                subject,
                id,
                payload,
                identity,
            }],
            writer.writer_sequence(),
        )
        .await?;
    input.shutdown().await;
    drop(input);

    let before = confirmed(&mut capture.observer).await?;
    let stop = CancellationToken::new();
    let reading = AtomicBool::new(false);
    let replacement = Box::pin(wamn_cdc_reader::run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &reading,
    ));
    let scenario = async {
        wait_for_gap(&capture.stream, &capture.config.target).await?;
        let (active, position): (bool, String) = sqlx::query_as(
            "SELECT active, confirmed_flush_lsn::text FROM pg_replication_slots WHERE slot_name = $1",
        )
        .bind(RETRY_CAPTURE)
        .fetch_one(&mut capture.observer)
        .await?;
        assert!(active);
        assert_eq!(position, before);
        assert!(!reading.load(Ordering::Relaxed));
        stop.cancel();
        Ok::<(), anyhow::Error>(())
    };
    timeout(WAIT, async { tokio::try_join!(replacement, scenario) }).await??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn replacement_checks_a_lost_batch_over_a_delayed_broker_connection() -> Result<()> {
    let mut capture = Box::pin(Capture::new(false)).await?;
    let publisher = capture.publisher(&capture.url).await?;
    capture.insert(MAX_BATCH_EVENTS.try_into()?).await?;
    let before = confirmed(&mut capture.observer).await?;
    let (mut input, writer) = capture.writer(&publisher).await?;
    let stored = tokio::sync::Notify::new();
    let interrupted = PublishFaults {
        broker: &writer,
        refuse_once: AtomicBool::new(false),
        crash_after_sequence: Some((writer.writer_sequence(), &stored)),
    };
    let verified = AtomicBool::new(false);
    let check = ReplayCheck {
        writer_sequence: writer.writer_sequence(),
        prefix: ReplayPrefix::default(),
        deadline: tokio::time::Instant::now() + WAIT,
        verified: &verified,
    };
    timeout(WAIT, async {
        tokio::select! {
            () = stored.notified() => Ok(()),
            result = drain_checked(&mut input, &capture.config, &interrupted, &|| false,
                &async |delay| { sleep(delay).await; false }, std::future::pending(), check) => {
                result.result.map_err(|error| error.source)?;
                anyhow::bail!("reader ended before the batch reply was lost");
            }
        }
    })
    .await??;
    input.shutdown().await;
    drop(input);
    assert_eq!(confirmed(&mut capture.observer).await?, before);
    let last = publisher.last_sequence().await?;
    let commit = commit_position(&capture.stream, last - 1).await?;

    let delay = Duration::from_millis(250);
    let (url, relay) = delayed_connection(&capture.url, delay).await?;
    let publisher = capture.publisher(&url).await?;
    let stop = CancellationToken::new();
    let reading = AtomicBool::new(false);
    let replacement = Box::pin(wamn_cdc_reader::run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &reading,
    ));
    let scenario = async {
        ready(&reading).await;
        loop {
            if commit_confirmed(&mut capture.observer, &commit).await? {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        let claim = capture.stream.get_raw_message(last + 1).await?;
        let target = &capture.config.target;
        assert_eq!(
            claim.subject.as_str(),
            name::capture_writer_subject(&target.org, &target.project, &target.env)
        );
        assert_eq!(publisher.last_sequence().await?, claim.sequence);
        stop.cancel();
        Ok::<(), anyhow::Error>(())
    };
    let result = timeout(Duration::from_secs(45), async {
        tokio::try_join!(replacement, scenario)
    })
    .await;
    relay.abort();
    result??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_staged_batch_from_the_old_reader_is_refused_after_a_replacement_claim() -> Result<()> {
    use async_nats::header::{HeaderMap, NATS_EXPECTED_LAST_SUBJECT_SEQUENCE};
    use async_nats::jetstream::response::Response;

    let mut capture = Box::pin(Capture::new(true)).await?;
    let client = capture.options.clone().connect(&capture.url).await?;
    let publisher = capture.publisher(&capture.url).await?;
    let source = Arc::clone(&capture.source);
    let candidate = publisher.writer_candidate(&capture.config.target).await?;
    let mut session = source
        .open(CancellationToken::new())
        .await
        .map_err(|error| error.source)?;
    let old = publisher
        .claim_writer(&capture.config.target, candidate)
        .await?;
    let target = &capture.config.target;
    let subject = subject(
        &target.org,
        &target.project,
        &target.env,
        "invoice",
        wamn_event::Op::Insert,
    );

    let mut headers = HeaderMap::new();
    headers.insert("Nats-Batch-Id", "staged-before-replacement");
    headers.insert("Nats-Batch-Sequence", "1");
    headers.insert(
        NATS_EXPECTED_LAST_SUBJECT_SEQUENCE,
        old.writer_sequence().to_string(),
    );
    headers.insert(
        "Nats-Expected-Last-Subject-Sequence-Subject",
        name::capture_writer_subject(&target.org, &target.project, &target.env),
    );
    let staged = client
        .request_with_headers(subject.clone(), headers, Bytes::new())
        .await?;
    ensure!(
        staged.payload.is_empty(),
        "JetStream did not stage the first event"
    );

    kill_sender(&mut capture.admin).await?;
    session.shutdown().await;
    drop(session);
    capture.insert(3).await?;
    let stop = CancellationToken::new();
    let reading = AtomicBool::new(false);
    let replacement = Box::pin(wamn_cdc_reader::run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &reading,
    ));
    let scenario = async {
        ready(&reading).await;

        let mut stream = capture.stream.clone();
        let claim = old.writer_sequence() + 1;
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM retry_source")
            .fetch_one(&mut capture.observer)
            .await?;
        let tail = claim + u64::try_from(rows)? + 1;
        while stream.info().await?.state.last_sequence < tail {
            sleep(Duration::from_millis(20)).await;
        }

        let mut headers = HeaderMap::new();
        headers.insert("Nats-Batch-Id", "staged-before-replacement");
        headers.insert("Nats-Batch-Sequence", "2");
        headers.insert("Nats-Batch-Commit", "1");
        let reply = client
            .request_with_headers(subject.clone(), headers, Bytes::new())
            .await?;
        let Response::Err { error } =
            serde_json::from_slice::<Response<serde_json::Value>>(&reply.payload)?
        else {
            anyhow::bail!("JetStream committed an old writer's batch");
        };
        assert_eq!(
            error.error_code(),
            jetstream::ErrorCode::STREAM_WRONG_LAST_SEQUENCE
        );

        let mut batch = None;
        for sequence in claim + 1..tail {
            let event = stream.get_raw_message(sequence).await?;
            let id = event
                .headers
                .get("Nats-Batch-Id")
                .context("committed batch ID")?;
            let expected: &async_nats::HeaderValue = batch.get_or_insert_with(|| id.clone());
            assert_eq!(id, expected);
        }
        assert_eq!(stream.info().await?.state.last_sequence, tail);
        stop.cancel();
        Ok::<(), anyhow::Error>(())
    };
    timeout(WAIT, async { tokio::try_join!(replacement, scenario) }).await??;
    Ok(())
}

async fn delayed_connection(
    url: &str,
    delay: Duration,
) -> Result<(String, JoinHandle<Result<()>>)> {
    let address: async_nats::ServerAddr = url.parse()?;
    let host = address.host().to_owned();
    let port = address.port();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("tls://{host}:{}", listener.local_addr()?.port());
    let relay = tokio::spawn(async move {
        let (client, _) = listener.accept().await?;
        let server = TcpStream::connect((host.as_str(), port)).await?;
        let (mut requests, mut client) = client.into_split();
        let (mut replies, mut server) = server.into_split();
        let respond = async {
            let mut buffer = vec![0; 64 * 1024];
            loop {
                let length = replies.read(&mut buffer).await?;
                if length == 0 {
                    return Ok::<(), std::io::Error>(());
                }
                sleep(delay).await;
                client.write_all(&buffer[..length]).await?;
            }
        };
        tokio::try_join!(tokio::io::copy(&mut requests, &mut server), respond)?;
        Ok(())
    });
    Ok((url, relay))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn invalidated_slot_stays_live_until_repaired_then_captures() -> Result<()> {
    use std::sync::atomic::AtomicUsize;
    use tracing_subscriber::layer::SubscriberExt as _;
    use wamn_cdc_reader::readiness::{Probes, serve};
    use wamn_env::capture_sql::{create_failover_capture_sql, drop_capture_sql};

    struct Gaps(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Gaps {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    if field.name() == "event" && format!("{value:?}") == "\"CDC_CAPTURE_GAP\"" {
                        self.0.fetch_add(1, Ordering::Relaxed);
                    }
                },
            );
        }
    }

    let mut capture = Box::pin(Capture::new(false)).await?;
    let publisher = capture.publisher(&capture.url).await?;
    database::execute(
        &mut capture.admin,
        "ALTER SYSTEM SET max_slot_wal_keep_size = 0",
    )
    .await?;
    database::execute(&mut capture.admin, "SELECT pg_reload_conf()").await?;
    timeout(WAIT, async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT setting = '0' FROM pg_settings WHERE name = 'max_slot_wal_keep_size'",
        )
        .fetch_one(&mut capture.observer)
        .await?
        {
            sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    database::execute(&mut capture.admin, "SELECT pg_switch_wal()").await?;
    database::execute(&mut capture.admin, "CHECKPOINT").await?;
    let lost: bool = sqlx::query_scalar(
        "SELECT invalidation_reason = 'wal_removed' FROM pg_replication_slots WHERE slot_name = $1",
    )
    .bind(RETRY_CAPTURE)
    .fetch_one(&mut capture.observer)
    .await?;
    assert!(lost);
    database::execute(
        &mut capture.admin,
        "ALTER SYSTEM RESET max_slot_wal_keep_size",
    )
    .await?;
    database::execute(&mut capture.admin, "SELECT pg_reload_conf()").await?;

    let reports = Arc::new(AtomicUsize::default());
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(Gaps(Arc::clone(&reports))),
    );
    let probes = Arc::new(Probes::default());
    probes.track(&capture.source);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let client = wamn_http_client::HttpClient::builder(WAIT)
        .https_only(false)
        .build()?;
    let probe = async |path: &str| {
        Ok::<_, anyhow::Error>(
            client
                .request(http::Method::GET, format!("http://{address}/{path}"))
                .send()
                .await?
                .status(),
        )
    };
    let stop = CancellationToken::new();
    let run = Box::pin(wamn_cdc_reader::run(
        &capture.source,
        &capture.config,
        &publisher,
        &stop,
        &probes.session_open,
    ));
    let observe = async {
        while reports.load(Ordering::Relaxed) == 0 {
            sleep(Duration::from_millis(20)).await;
        }
        // Leave the position invalid across a retry.
        for delay in [Duration::ZERO, Duration::from_secs(12)] {
            sleep(delay).await;
            assert_eq!(probe("livez").await?, http::StatusCode::OK);
            assert_eq!(
                probe("readyz").await?,
                http::StatusCode::SERVICE_UNAVAILABLE
            );
            assert_eq!(reports.load(Ordering::Relaxed), 1);
        }
        // Apply the same PostgreSQL repair as control. The service fixture
        // has no Deployment or control Job.
        database::execute(&mut capture.admin, &drop_capture_sql(RETRY_CAPTURE)).await?;
        database::execute(
            &mut capture.admin,
            &create_failover_capture_sql(RETRY_CAPTURE),
        )
        .await?;
        ready(&probes.session_open).await;
        assert_eq!(probe("readyz").await?, http::StatusCode::OK);
        let claim = publisher.last_sequence().await?;
        sqlx::query("INSERT INTO retry_source VALUES (1)")
            .execute(&mut capture.admin)
            .await?;
        while publisher.last_sequence().await? == claim {
            sleep(Duration::from_millis(20)).await;
        }
        let message = capture.stream.get_raw_message(claim + 1).await?;
        let SourceEvent::Cdc(_) = SourceEvent::decode(&message.payload)?;
        assert_eq!(reports.load(Ordering::Relaxed), 1);
        stop.cancel();
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = serve(listener, Arc::clone(&probes)) => match result {},
        result = timeout(Duration::from_secs(90), async { tokio::try_join!(run, observe) }) => { result??; }
    }
    Ok(())
}
