//! Exercise the sender across process restarts and platform failures.
#[path = "support/commands.rs"]
mod commands;
#[path = "support/platform.rs"]
mod platform;
mod support;

use commands::{command, output};
use platform::Platform;
use serde_json::json;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use support::{Edge, ROLE, copy_bundle, pseudo_terminal, write_config};

fn requests_config(directory: &std::path::Path) -> std::path::PathBuf {
    let path = directory.join("edge.toml");
    let config = format!(
        r#"
[target]
org = "{}"
project = "{}"
env = "{}"
[release]
dir = "."
digest = "{}"
[store]
db = "{}"
"#,
        support::ORG,
        support::PROJECT,
        support::ENV,
        wamn_digest::bytes_sha256(&[]),
        directory.join("edge.db").display()
    );
    std::fs::write(&path, config).unwrap();
    path
}

#[test]
fn list_reports_a_busy_store_without_a_socket() {
    let dir = tempfile::tempdir().unwrap();
    let path = requests_config(dir.path());
    let lock = std::fs::File::create(dir.path().join("edge.db.lock")).unwrap();
    lock.try_lock().unwrap();
    let result = command(&path, &["requests", "list"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("starting or stopping"));
}

#[tokio::test]
async fn retry_without_an_answer_reports_an_unknown_result_and_leaves_the_store_alone() {
    use http_body_util::BodyExt as _;
    use hyper::{Request, Response, body::Incoming, service::service_fn};
    use hyper_util::rt::TokioIo;

    let dir = tempfile::tempdir().unwrap();
    let path = requests_config(dir.path());
    let listener = tokio::net::UnixListener::bind(dir.path().join("edge.db.sock")).unwrap();
    let client =
        tokio::task::spawn_blocking(move || command(&path, &["requests", "retry", "--all"]));
    let (stream, _) = tokio::time::timeout(support::STEP, listener.accept())
        .await
        .unwrap()
        .unwrap();
    let service = service_fn(|request: Request<Incoming>| async move {
        request.into_body().collect().await.unwrap();
        Err::<Response<http_body_util::Empty<bytes::Bytes>>, _>(std::io::Error::other("disconnect"))
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .await;
    let result = client.await.unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("result is not known"));
    assert!(!dir.path().join("edge.db").exists());
}

#[tokio::test]
async fn offline_writes_survive_restart_and_repeat_the_same_request_after_a_lost_answer() {
    let dir = tempfile::tempdir().unwrap();
    let (mut server, _token) = Platform::new(dir.path()).await;
    let (mut input, device) = pseudo_terminal();
    let path = write_config(
        dir.path(),
        copy_bundle(dir.path()),
        &device,
        ROLE,
        &server.config,
    );
    let mut edge = Edge::start(&path).await;
    input.write_all(b"first\nsecond\n").unwrap();
    edge.wait_for(|s| {
        let c = &s["connections"]["readings"];
        c["waiting"] == 2 && c["last_error"].is_string() && c["up"] == false
    })
    .await;
    edge.kill();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.path().join("edge.db"))
        .read_only(true);
    let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
    let attempts: i64 = sqlx::query_scalar("SELECT sum(attempts) FROM pending_request")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(attempts, 0);
    pool.close().await;
    server.start();
    let edge = Edge::start(&path).await;
    let first = server.next().await;
    assert!(first.authorized);
    assert_eq!(first.path, "/plant/app/api/counter/create");
    assert_eq!(first.body[0]["label"], "first");
    assert_eq!(
        first.body[0]["idempotency_key"],
        first.body[0]["request_id"]
    );
    let mut applied = std::collections::HashSet::new();
    applied.insert(first.body[0]["request_id"].to_string());
    edge.kill();
    let mut edge = Edge::start(&path).await;
    let repeat = server.next().await;
    assert_eq!(repeat.body, first.body);
    assert!(!applied.insert(repeat.body[0]["request_id"].to_string()));
    repeat.accept();
    let second = server.next().await;
    assert_eq!(second.body[0]["label"], "second");
    assert!(applied.insert(second.body[0]["request_id"].to_string()));
    second.accept();
    edge.wait_for(|s| s["connections"]["readings"]["waiting"] == 0)
        .await;
    edge.stop().await;
}

#[tokio::test]
async fn token_replacement_recovers_and_counted_failures_do_not_block_later_writes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut server, token) = Platform::new(dir.path()).await;
    server.start();
    std::fs::write(token.path(), "expired").unwrap();
    let (mut input, device) = pseudo_terminal();
    let path = write_config(
        dir.path(),
        copy_bundle(dir.path()),
        &device,
        ROLE,
        &server.config,
    );
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut edge = Edge::start_with_log(&path, log.reopen().unwrap().into()).await;
    assert_eq!(
        std::fs::metadata(dir.path().join("edge.db.sock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(command(&path, &["requests", "list"]).status.success());
    input.write_all(b"fails\nrecovers\n").unwrap();
    let bad = server.next().await;
    assert!(!bad.authorized);
    bad.answer(401, json!({}));
    edge.wait_for(|s| s["connections"]["readings"]["last_error"] == "HTTP 401")
        .await;
    std::fs::write(token.path(), "device-test").unwrap();
    let first = server.next().await;
    assert!(first.authorized);
    assert_eq!(first.body[0]["label"], "fails");
    first.answer(200, json!({"unexpected":true}));
    let next = server.next().await;
    assert_eq!(next.body[0]["label"], "recovers");
    next.answer(503, json!({}));
    let failed = server.next().await;
    assert_eq!(failed.body[0]["label"], "fails");
    let failed_body = failed.body.clone();
    failed.answer(
        404,
        json!({"error":{"code":"missing","detail":{"field":"label"}}}),
    );
    let recovered = server.next().await;
    assert_eq!(recovered.body[0]["label"], "recovers");
    recovered.accept();
    edge.wait_for(|s| {
        let c = &s["connections"]["readings"];
        c["waiting"] == 0 && c["failed"] == 1 && c["up"] == true && c["last_success"].is_string()
    })
    .await;
    let status = output(&path, &["status"]);
    assert!(
        status
            .lines()
            .any(|line| line == "connection.readings.last_error\tHTTP 404 missing")
    );
    edge.stop().await;

    let events = std::fs::read_to_string(log.path()).unwrap();
    let mut failures = events
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| event["severity"] == "error");
    let event = failures.next().expect("a failed request is logged");
    let fields: serde_json::Value =
        serde_json::from_str(event["fields_json"].as_str().unwrap()).unwrap();
    assert_eq!(fields["attempts"], 2);
    assert_eq!(fields["code"], "missing");
    assert_eq!(fields["status"], 404);
    assert!(failures.next().is_none());

    let mut restarted = Edge::start(&path).await;
    input.write_all(b"later\n").unwrap();
    let later = server.next().await;
    assert_eq!(later.body[0]["label"], "later");
    later.accept();
    restarted
        .wait_for(|s| s["connections"]["readings"]["waiting"] == 0)
        .await;
    restarted.stop().await;
    let list = output(&path, &["requests", "list", "--failed"]);
    let fields: Vec<_> = list.lines().nth(1).unwrap().split('\t').collect();
    assert_eq!(fields[5], "2");
    assert!(fields[7].contains("missing"));
    assert!(!list.contains("request_id"));
    let id = fields[0];
    output(&path, &["requests", "retry", id]);
    assert!(!command(&path, &["requests", "retry", id]).status.success());
    let list = output(&path, &["requests", "list"]);
    assert_eq!(list.lines().nth(1).unwrap().split('\t').nth(5), Some("0"));
    let mut restarted = Edge::start(&path).await;
    let retry = server.next().await;
    assert_eq!(retry.body, failed_body);
    retry.accept();
    restarted
        .wait_for(|s| s["connections"]["readings"]["waiting"] == 0)
        .await;
    restarted.stop().await;
}

#[tokio::test]
async fn all_writes_recover_before_the_attempt_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (mut server, _token) = Platform::new(dir.path()).await;
    server.start();
    let (mut input, device) = pseudo_terminal();
    let path = write_config(
        dir.path(),
        copy_bundle(dir.path()),
        &device,
        ROLE,
        &server.config,
    );
    let mut edge = Edge::start(&path).await;
    input.write_all(b"first\nsecond\n").unwrap();
    edge.wait_for(|s| s["connections"]["readings"]["waiting"] == 2)
        .await;
    let mut requests = Vec::new();
    for _ in 0..2 {
        let call = server.next().await;
        requests.push(call.body.clone());
        call.answer(503, json!({}));
    }
    for body in requests {
        let call = server.next().await;
        assert_eq!(call.body, body);
        call.accept();
    }
    edge.wait_for(|s| {
        s["connections"]["readings"]["waiting"] == 0 && s["connections"]["readings"]["failed"] == 0
    })
    .await;
    edge.stop().await;
}

#[tokio::test]
async fn full_store_still_records_errors_and_drains() {
    for policy in ["refuse_new", "delete_oldest"] {
        let dir = tempfile::tempdir().unwrap();
        let (mut server, _token) = Platform::new(dir.path()).await;
        server.start();
        let (mut input, device) = pseudo_terminal();
        let path = write_config(
            dir.path(),
            copy_bundle(dir.path()),
            &device,
            ROLE,
            &server.config,
        );
        let config = std::fs::read_to_string(&path)
            .unwrap()
            .replace("max_frame = 16", "max_frame = 40000")
            .replace(
                "[store]",
                &format!("[store]\nmax_bytes=64000\nwhen_full=\"{policy}\""),
            );
        std::fs::write(&path, config).unwrap();
        let mut edge = Edge::start(&path).await;
        writeln!(input, "{}", "a".repeat(35000)).unwrap();
        let first = server.next().await;
        writeln!(input, "{}", "b".repeat(35000)).unwrap();
        let retained = if policy == "refuse_new" {
            edge.wait_for(|s| s["device"]["failed_calls"] == 1).await;
            first
        } else {
            edge.wait_for(|s| s["connections"]["readings"]["lost"] == 1)
                .await;
            first.accept();
            let replacement = server.next().await;
            assert!(
                replacement.body[0]["label"]
                    .as_str()
                    .unwrap()
                    .starts_with('b')
            );
            replacement
        };
        let body = retained.body.clone();
        retained.answer(503, json!({}));
        let retry = server.next().await;
        assert_eq!(retry.body, body);
        retry.accept();
        edge.wait_for(|s| {
            s["connections"]["readings"]["waiting"] == 0
                && s["connections"]["readings"]["last_error"] == "HTTP 503"
        })
        .await;
        edge.stop().await;
    }
}

#[tokio::test]
async fn retry_all_resets_failed_requests_and_delete_removes_one_request() {
    let dir = tempfile::tempdir().unwrap();
    let (mut server, _token) = Platform::new(dir.path()).await;
    server.start();
    let (mut input, device) = pseudo_terminal();
    let path = write_config(
        dir.path(),
        copy_bundle(dir.path()),
        &device,
        ROLE,
        &server.config.replace("max_attempts=2", "max_attempts=1"),
    );
    let mut edge = Edge::start(&path).await;
    input.write_all(b"first\nsecond\n").unwrap();
    for _ in 0..2 {
        server.next().await.answer(503, json!({}));
    }
    edge.wait_for(|s| s["connections"]["readings"]["failed"] == 2)
        .await;
    edge.stop().await;
    output(&path, &["requests", "retry", "--all"]);
    let failed = output(&path, &["requests", "list", "--failed"]);
    assert!(failed.lines().nth(1).is_none());
    let list = output(&path, &["requests", "list"]);
    let mut rows = list.lines().skip(1);
    let first = rows.next().unwrap().split('\t').next().unwrap();
    let second = rows.next().unwrap();
    assert_eq!(second.split('\t').nth(5), Some("0"));
    output(&path, &["requests", "delete", first]);
    assert!(
        !command(&path, &["requests", "delete", first])
            .status
            .success()
    );
    assert!(
        !command(&path, &["requests", "retry", first])
            .status
            .success()
    );
    let remaining = output(&path, &["requests", "list"]);
    assert_eq!(remaining.lines().nth(1), Some(second));
}

#[tokio::test]
async fn live_retry_ends_reconnect_delay_and_deleted_ids_stay_unused() {
    let dir = tempfile::tempdir().unwrap();
    let (mut server, _token) = Platform::new(dir.path()).await;
    server.start();
    let (mut input, device) = pseudo_terminal();
    // The reconnect delay exceeds the wait for server.next().
    let settings = server
        .config
        .replace("max_attempts=2", "max_attempts=1")
        .replace("wait_seconds=1", "wait_seconds=120");
    let path = write_config(
        dir.path(),
        copy_bundle(dir.path()),
        &device,
        ROLE,
        &settings,
    );
    let mut edge = Edge::start(&path).await;
    input.write_all(b"retry\nremove\n").unwrap();
    let first = server.next().await;
    let request_id = first.body[0]["request_id"].clone();
    first.answer(503, json!({}));
    server.next().await.answer(401, json!({}));
    edge.wait_for(|s| s["connections"]["readings"]["last_error"] == "HTTP 401")
        .await;
    let list = output(&path, &["requests", "list"]);
    let mut ids = list
        .lines()
        .skip(1)
        .map(|line| line.split_once('\t').unwrap().0);
    let retry = ids.next().unwrap();
    let removed = ids.next().unwrap();
    output(&path, &["requests", "delete", removed]);
    assert!(
        !command(&path, &["requests", "delete", removed])
            .status
            .success()
    );
    output(&path, &["requests", "retry", retry]);
    let call = server.next().await;
    assert_eq!(call.body[0]["request_id"], request_id);
    call.accept();
    edge.wait_for(|s| s["connections"]["readings"]["waiting"] == 0)
        .await;
    input.write_all(b"before\n").unwrap();
    server.next().await.answer(503, json!({}));
    edge.wait_for(|s| s["connections"]["readings"]["failed"] == 1)
        .await;
    let list = output(&path, &["requests", "list", "--failed"]);
    let newest = list.lines().nth(1).unwrap().split_once('\t').unwrap().0;
    assert!(newest.parse::<i64>().unwrap() > removed.parse::<i64>().unwrap());
    output(&path, &["requests", "delete", newest]);
    edge.stop().await;

    let edge = Edge::start(&path).await;
    input.write_all(b"new\n").unwrap();
    let call = server.next().await;
    let list = output(&path, &["requests", "list"]);
    let new = list.lines().nth(1).unwrap().split_once('\t').unwrap().0;
    assert!(new.parse::<i64>().unwrap() > newest.parse::<i64>().unwrap());
    call.accept();
    edge.stop().await;
}

#[tokio::test]
async fn stores_in_one_directory_have_independent_status_and_requests() {
    let dir = tempfile::tempdir().unwrap();
    let digest = copy_bundle(dir.path());
    let (mut first_input, first_device) = pseudo_terminal();
    let (mut second_input, second_device) = pseudo_terminal();
    let config = write_config(dir.path(), digest, &second_device, ROLE, support::OFFLINE);
    let second = dir.path().join("second.toml");
    std::fs::write(
        &second,
        std::fs::read_to_string(config)
            .unwrap()
            .replace("edge.db", "second.db"),
    )
    .unwrap();
    let first = write_config(dir.path(), digest, &first_device, ROLE, support::OFFLINE);

    let mut a = Edge::start(&first).await;
    let mut b = Edge::start(&second).await;
    first_input.write_all(b"one\n").unwrap();
    second_input.write_all(b"two\nthree\n").unwrap();
    b.wait_for(|s| s["connections"]["readings"]["waiting"] == 2)
        .await;
    a.wait_for(|s| s["connections"]["readings"]["waiting"] == 1)
        .await;

    let list = output(&first, &["requests", "list"]);
    let id = list.lines().nth(1).unwrap().split_once('\t').unwrap().0;
    let contains_id = |path: &std::path::Path| {
        output(path, &["requests", "list"])
            .lines()
            .skip(1)
            .any(|line| line.split_once('\t').unwrap().0 == id)
    };
    assert!(contains_id(&second));
    output(&first, &["requests", "delete", id]);
    assert!(!contains_id(&first));
    assert!(contains_id(&second));
    a.stop().await;
    b.stop().await;
}
