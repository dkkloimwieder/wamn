use super::*;
use crate::bound_http::tests::{capture_calls, fields};
use futures_util::FutureExt as _;
use wamn_postgres::SqlError;

fn app() -> AppConfig {
    AppConfig {
        org: "acme".parse().unwrap(),
        project: "shop".parse().unwrap(),
        env: "dev".parse().unwrap(),
        app: "sales".parse().unwrap(),
        grant_cache_seconds: 0,
        screen_topics: std::collections::BTreeMap::new(),
        connections: vec![],
        components: vec![],
    }
}

/// A sender whose credentials do not exist, so each attempt fails before a connect.
fn unconnected(capacity: u32) -> TopicSender {
    let connection = NativeConnection {
        server: "nats://127.0.0.1:1".into(),
        context: tokio::sync::OnceCell::new(),
    };
    TopicSender::new(Arc::new(connection), capacity)
}

fn message(body: usize) -> TopicMessage {
    let mut trace = http::HeaderMap::new();
    trace.insert(
        "traceparent",
        "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
            .parse()
            .unwrap(),
    );
    trace.insert("tracestate", "vendor=1".parse().unwrap());
    TopicMessage::new(
        &app(),
        "orders.order.done".parse().unwrap(),
        3,
        &trace,
        "b".repeat(body),
    )
}

fn queued(sender: &TopicSender) -> (TopicQueue, [String; 2]) {
    let queue = TopicQueue::default();
    let ids = [message(10), message(10)].map(|message| {
        let id = message.id.to_string();
        queue.push(message, sender).unwrap();
        id
    });
    (queue, ids)
}

#[test]
fn a_saved_message_keeps_its_id_depth_and_trace() {
    let sent = message(10);
    let id = sent.id;
    let saved: Vec<(String, String)> = sent
        .headers()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    let restore = |saved: &[(String, String)]| {
        TopicMessage::from_headers(
            sent.subject.clone(),
            sent.topic.clone(),
            saved,
            "b".repeat(10),
        )
    };
    let restored = restore(&saved).unwrap();
    assert_eq!(restored.id, id);
    assert_eq!(restored.headers, sent.headers);
    assert_eq!(restored.body, sent.body);
    for missing in [NATS_MESSAGE_ID.as_ref(), wamn_event::DEPTH_HEADER] {
        let mut saved = saved.clone();
        saved.retain(|(name, _)| name != missing);
        assert!(restore(&saved).is_none(), "{missing}");
    }
}

#[test]
fn queue_refuses_messages_over_its_limits() {
    let sender = unconnected(HELD_BYTES);
    let queue = TopicQueue::default();
    let empty = message(0).size();
    queue.push(message(1_000_000), &sender).unwrap();
    let rest = TRANSACTION_BYTES - (1_000_000 + empty) - empty;
    queue.push(message(rest), &sender).unwrap();
    assert!(matches!(
        queue.push(message(0), &sender),
        Err(PublishError::TooLarge)
    ));
    queue
        .close()
        .settle(&Err(CommitFailure::RolledBack(SqlError::DeadlineElapsed)));
    assert!(matches!(
        queue.push(message(0), &sender),
        Err(PublishError::Unavailable)
    ));

    let one = unconnected(u32::try_from(empty).unwrap());
    let queue = TopicQueue::default();
    queue.push(message(0), &one).unwrap();
    assert!(matches!(
        queue.push(message(0), &one),
        Err(PublishError::Unavailable)
    ));
}

#[tokio::test(start_paused = true)]
async fn only_an_unknown_commit_and_a_lost_message_log_an_error() {
    let (_guard, lines) = capture_calls(true);
    let sender = unconnected(HELD_BYTES);
    let all_free = || assert_eq!(sender.free.available_permits(), HELD_BYTES as usize);

    let (queue, _) = queued(&sender);
    drop(queue);
    all_free();
    let (queue, _) = queued(&sender);
    queue
        .close()
        .settle(&Err(CommitFailure::RolledBack(SqlError::DeadlineElapsed)));
    all_free();
    assert!(lines.try_recv().is_err());

    let (queue, ids) = queued(&sender);
    queue
        .close()
        .settle(&Err(CommitFailure::Uncertain(SqlError::DeadlineElapsed)));
    let (queue, dropped_ids) = queued(&sender);
    let commit = async {
        let messages = queue.close();
        std::future::pending::<()>().await;
        messages.settle(&Ok(()));
    };
    assert!(commit.now_or_never().is_none());
    all_free();
    for ids in [ids, dropped_ids] {
        let line = lines.try_recv().unwrap();
        assert_eq!(line["severity"], "error");
        let line = line.to_string();
        assert!(ids.iter().all(|id| line.contains(id)));
    }
    assert!(lines.try_recv().is_err());

    let (queue, ids) = queued(&sender);
    let committed = Instant::now();
    queue.close().settle(&Ok(()));
    sender.drain().await;
    assert_eq!(committed.elapsed(), RETRY_LIMIT);
    let mut lost = [(); 2].map(|()| fields(&lines.try_recv().unwrap()));
    lost.sort_by_key(|line| line["message_id"].to_string());
    for (line, id) in lost.iter().zip(&ids) {
        assert_eq!(line["message_id"], id.as_str());
        assert_eq!(line["app"], "sales");
        assert_eq!(line["topic"], "orders.order.done");
        assert_eq!(line["cause"], "read NATS credentials");
    }
    assert!(lines.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn retries_double_their_wait_until_the_limit() {
    let hung = |limit| async move {
        tokio::time::sleep_until(limit).await;
        Err(SendFailure::NoAcknowledgement)
    };
    for (hangs, starts) in [
        (
            false,
            &[0, 500, 1_500, 3_500, 7_500, 12_500, 17_500, 22_500, 27_500][..],
        ),
        (true, &[0, 5_500, 11_500, 18_500, 27_500][..]),
    ] {
        let committed = Instant::now();
        let mut seen = Vec::new();
        let result = retry(committed, &Semaphore::new(1), |limit| {
            seen.push(committed.elapsed().as_millis());
            hung(if hangs { limit } else { Instant::now() })
        })
        .await;
        assert!(matches!(result, Err(SendFailure::NoAcknowledgement)));
        assert_eq!(seen, starts);
        assert_eq!(committed.elapsed(), RETRY_LIMIT);
    }
}

#[tokio::test(start_paused = true)]
async fn each_message_of_a_large_commit_retries_from_the_commit() {
    let (_guard, lines) = capture_calls(true);
    // Each attempt fails at once until this connect starts, and waits for its limit after.
    let hang_connect = |sender: &TopicSender| {
        let connection = Arc::clone(&sender.connection);
        tokio::spawn(async move {
            connection.context.get_or_init(std::future::pending).await;
        });
    };
    let commit = |sender: &TopicSender, count| {
        let queue = TopicQueue::default();
        for _ in 0..count {
            queue.push(message(0), sender).unwrap();
        }
        queue.close().settle(&Ok(()));
    };
    let causes = || {
        let mut causes = std::collections::BTreeMap::new();
        for line in lines.try_iter() {
            *causes
                .entry(fields(&line)["cause"].to_string())
                .or_insert(0) += 1;
        }
        causes
    };

    // The last attempt of each message is before the connect hangs.
    let sender = unconnected(HELD_BYTES);
    let count = PARALLEL_SENDS + 1;
    commit(&sender, count);
    tokio::time::sleep(Duration::from_secs(28)).await;
    hang_connect(&sender);
    sender.drain().await;
    assert_eq!(
        causes(),
        [("\"read NATS credentials\"".into(), count)].into()
    );

    // Each attempt takes its full limit, so one message never gets a turn.
    let sender = unconnected(HELD_BYTES);
    hang_connect(&sender);
    tokio::task::yield_now().await;
    let turns = RETRY_LIMIT.as_secs() / ATTEMPT_LIMIT.as_secs();
    let count = PARALLEL_SENDS * usize::try_from(turns).unwrap();
    commit(&sender, count + 1);
    sender.drain().await;
    assert_eq!(
        causes(),
        [
            ("\"connect to NATS timed out\"".into(), count),
            ("\"no attempt before the retry limit\"".into(), 1),
        ]
        .into()
    );
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn committed_messages_arrive_once() -> anyhow::Result<()> {
    let (server, context) = crate::topic::tests::nats(1 << 20).await?;
    let mut stream = context.get_stream("TOPIC").await?;
    let sender = TopicSender::new(
        Arc::new(NativeConnection {
            server: server.url().into(),
            context: tokio::sync::OnceCell::from(Arc::new(context)),
        }),
        HELD_BYTES,
    );

    let (queue, ids) = queued(&sender);
    queue.close().settle(&Ok(()));
    sender.drain().await;
    assert_eq!(stream.info().await?.state.messages, 2);
    let mut stored = Vec::new();
    for sequence in 1..=2 {
        let message = stream.get_raw_message(sequence).await?;
        assert_eq!(
            message.subject.as_str(),
            "topic.acme.dev.shop.sales.orders.order.done"
        );
        assert_eq!(message.payload, "b".repeat(10));
        let header = |name: &str| message.headers.get(name).unwrap().to_string();
        assert_eq!(header("wamn-depth"), "3");
        assert_eq!(
            header("traceparent"),
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"
        );
        assert_eq!(header("tracestate"), "vendor=1");
        stored.push(header("Nats-Msg-Id"));
    }
    stored.sort();
    assert_eq!(stored, ids);

    server.pause().await?;
    let (queue, _) = queued(&sender);
    queue.close().settle(&Ok(()));
    // The first attempt ends without an acknowledgement and the second one starts.
    tokio::time::sleep(ATTEMPT_LIMIT + Duration::from_secs(2)).await;
    assert_ne!(sender.free.available_permits(), HELD_BYTES as usize);
    server.unpause().await?;
    sender.drain().await;
    assert_eq!(stream.info().await?.state.messages, 4);
    Ok(())
}
