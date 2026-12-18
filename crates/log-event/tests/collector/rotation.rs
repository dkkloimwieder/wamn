//! Follow one encoded event across kubelet log rotations.

use std::os::unix::fs::symlink;
use std::process::Command;

use super::*;
use wamn_log_event::MESSAGE_LIMIT;

// BODY_LIMIT is private. Ask the encoder for its accepted prefix, then emit
// complete bodies of that size. Each byte needs six bytes in the JSON line.
fn full_event() -> Result<Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    let layer = JsonLayer {
        service: "collector-test",
        writer: move |line| tx.send(line).unwrap(),
    };
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    let send = |size, details: &Value| -> Result<Value> {
        let request = vec![1; size];
        let response = vec![2; size];
        let context = LogContext {
            connection: Some(Connection {
                connection_id: Some("collector"),
                log_payload: true,
                request_body: Body::Complete(&request),
                response_body: Body::Complete(&response),
            }),
            ..Default::default()
        };
        emit(
            Severity::Error,
            &context,
            &"\u{3}".repeat(MESSAGE_LIMIT),
            details.as_object().context("details")?,
        );
        Ok(serde_json::from_slice(&rx.try_recv()?)?)
    };
    let mut size = FIELDS_LIMIT;
    loop {
        let sample = send(size, &json!({}))?;
        let accepted = sample["request_body"]
            .as_str()
            .context("encoded body")?
            .len();
        if accepted < size {
            size = accepted;
            break;
        }
        size *= 2;
    }
    let sample = send(size, &json!({"details":"\\".repeat(FIELDS_LIMIT)}))?;
    let fields: Value =
        serde_json::from_str(sample["fields_json"].as_str().context("encoded fields")?)?;
    let event = send(size, &json!({"details":fields["details"]}))?;
    ensure!(
        event["truncated"].is_null()
            && event["fields_json"]
                .as_str()
                .is_some_and(|s| s.len() == FIELDS_LIMIT),
        "full fixture did not fill the fields budget exactly"
    );
    Ok(event)
}

async fn write_event(path: &Path, mut file: File, line: &[u8], rotations: usize) -> Result<()> {
    let mut previous = None;
    // The two rotations observed on the node left 40 and 785 partial lines.
    let mut boundaries = [40, 40 + 785].into_iter().take(rotations).peekable();
    let mut parts = line.chunks(16 * 1024).enumerate().peekable();
    while let Some((index, part)) = parts.next() {
        if boundaries.next_if_eq(&index).is_some() {
            // Give Tail time to consume the old file before the writer reopens it.
            sleep(Duration::from_secs(1)).await;
            let rotated = path.with_file_name(Utc::now().format("0.log.%Y%m%d-%H%M%S").to_string());
            fs::rename(path, &rotated)?;
            file = File::create(path)?;
            if let Some(older) = previous.replace(rotated) {
                ensure!(
                    Command::new("gzip").arg(older).status()?.success(),
                    "gzip failed"
                );
            }
        }
        let time = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        let flag = if parts.peek().is_some() { 'P' } else { 'F' };
        write!(file, "{time} stdout {flag} ")?;
        file.write_all(part)?;
        file.write_all(b"\n")?;
    }
    ensure!(boundaries.next().is_none(), "event ended before rotation");
    Ok(())
}

async fn observe(rotations: usize, event: &Value, line: &[u8], results: &Path) -> Result<Value> {
    let (rustfs, endpoint, credential) = start_object_store(BUCKET).await?;
    let (access, secret) = writer_account(&rustfs).await?;
    let url = endpoint.origin().ascii_serialization();
    let store = s3(
        &endpoint.into(),
        BUCKET,
        &credential,
        Duration::from_secs(10),
        |ip| ip == Ipv4Addr::LOCALHOST,
    )?
    .store;
    let work = tempfile::tempdir()?;
    let input = work.path().join("containers");
    for dir in [
        input.join("pod"),
        work.path().join("tail"),
        work.path().join("s3"),
    ] {
        fs::create_dir_all(dir)?;
    }
    let path = input.join("pod/0.log");
    let file = File::create(&path)?;
    symlink(
        "pod/0.log",
        input.join(format!(
            "{POD}_{NAMESPACE}_{CONTAINER}-{}.log",
            "a".repeat(64)
        )),
    )?;
    let collector = start_collector(&input, work.path(), "64M", url, access, secret).await?;
    sleep(Duration::from_secs(1)).await;
    write_event(&path, file, line, rotations).await?;
    // Tail checks rotated files every five seconds. Allow two checks and
    // time for the filters and S3 worker to finish uploading late pieces.
    sleep(Duration::from_secs(16) + 2 * UPLOAD_TIMEOUT).await;
    let log_path = results.join(format!("rotation-{rotations}.log"));
    let mut log = collector.stderr_to_vec().await?;
    log.extend(collector.stdout_to_vec().await?);
    fs::write(&log_path, &log)?;
    let log = String::from_utf8_lossy(&log);
    let diagnostics: Vec<_> = log
        .lines()
        .filter(|line| {
            let level = line
                .split(']')
                .nth(1)
                .and_then(|field| field.trim().strip_prefix('['));
            matches!(level.map(str::trim), Some("warn" | "error"))
        })
        .collect();
    let mut whole = 0;
    let mut rows = 0;
    let mut pieces = Vec::new();
    let archive = work.path().join("archive.gz");
    for key in list_keys(&store).await? {
        let bytes = store.get(&ObjectPath::new(&key)?).await?.bytes().await?;
        fs::write(&archive, bytes)?;
        let output = Command::new("gzip").arg("-dc").arg(&archive).output()?;
        ensure!(output.status.success(), "archive decompression failed");
        for row in serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Value>() {
            let mut row = row?;
            rows += 1;
            if row == *event {
                whole += 1;
            } else if row["audience"] == "platform" && row["event_id"].is_null() {
                let Value::String(text) = row["message"].take() else {
                    anyhow::bail!("missing platform text")
                };
                pieces.push((row["time"].take(), text));
            }
        }
    }
    pieces.sort_by(|a, b| a.0.as_str().cmp(&b.0.as_str()));
    let sizes: Vec<_> = pieces.iter().map(|(_, s)| s.len()).collect();
    let joined = pieces
        .iter()
        .flat_map(|(_, s)| s.bytes())
        .eq(line.iter().copied());
    Ok(json!({
        "rotations": rotations, "whole": whole, "rows": rows,
        "pieces": pieces.len(), "piece_bytes": sizes, "bytes": sizes.iter().sum::<usize>(),
        "join_to_event": joined, "log": log_path, "diagnostics": diagnostics,
        "exit_code": collector.exit_code().await?
    }))
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn collector_preserves_rotated_event() -> Result<()> {
    let results = match std::env::var_os("WAMN_RESULTS").filter(|p| !p.is_empty()) {
        Some(path) => path.into(),
        None => tempfile::tempdir()?.keep(),
    };
    fs::create_dir_all(&results)?;
    let mut event = full_event()?;
    let line = serde_json::to_vec(&event)?;
    event["cluster"] = json!(CLUSTER);
    event["namespace"] = json!(NAMESPACE);
    event["pod"] = json!(POD);
    event["container"] = json!(CONTAINER);
    let run = |n| observe(n, &event, &line, &results);
    let (control, once, twice) = tokio::try_join!(run(0), run(1), run(2))?;
    let cases = [control, once, twice];
    let path = results.join("rotation.json");
    fs::write(
        &path,
        serde_json::to_vec_pretty(&json!({"event_bytes":line.len(),"cases":cases}))?,
    )?;
    println!("{}", path.display());
    ensure!(
        cases
            .iter()
            .all(|c| c["whole"] == 1 && c["rows"] == 1 && c["exit_code"].is_null()),
        "expected one intact event in every case"
    );
    Ok(())
}
