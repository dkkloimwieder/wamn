//! Follow one encoded event across kubelet log rotations.

use std::os::unix::fs::symlink;
use std::process::Command;

use super::*;
use wamn_log_event::MESSAGE_LIMIT;

// BODY_LIMIT is private. Ask the encoder for its accepted prefix, then emit
// complete bodies of that size. Each byte needs six bytes in the JSON line.
fn full_event(application_source: bool) -> Result<Value> {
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
            ..if application_source {
                application()
            } else {
                LogContext::default()
            }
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

async fn write_event(
    path: &Path,
    mut file: File,
    line: &[u8],
    rotations: usize,
) -> Result<BTreeSet<String>> {
    let mut times = BTreeSet::new();
    let mut previous = None;
    // The two rotations observed on the node left 40 and 785 partial lines.
    let mut boundaries = [40, 40 + 785].into_iter().take(rotations).peekable();
    let mut parts = line.chunks(16 * 1024).enumerate().peekable();
    while let Some((index, part)) = parts.next() {
        if boundaries.next_if_eq(&index).is_some() {
            // The kubelet checks log sizes every 10 seconds by default.
            sleep(Duration::from_secs(10)).await;
            let rotated = path.with_file_name(Utc::now().format("0.log.%Y%m%d-%H%M%S").to_string());
            fs::rename(path, &rotated)?;
            // Tail looks for the new file once at the rename. Only its path scan finds this one.
            sleep(Duration::from_secs(1)).await;
            file = File::create(path)?;
            if let Some(older) = previous.replace(rotated) {
                ensure!(
                    Command::new("gzip").arg(older).status()?.success(),
                    "gzip failed"
                );
            }
        }
        // Whole milliseconds, as in write_input. Lines can share one, but the pieces that
        // rotation makes start at least one second apart, so their order stays clear.
        let time = Utc::now()
            .trunc_subsecs(3)
            .to_rfc3339_opts(SecondsFormat::Nanos, true);
        let flag = if parts.peek().is_some() { 'P' } else { 'F' };
        write!(file, "{time} stdout {flag} ")?;
        times.insert(time);
        file.write_all(part)?;
        file.write_all(b"\n")?;
    }
    ensure!(boundaries.next().is_none(), "event ended before rotation");
    Ok(times)
}

async fn observe(rotations: usize, event: &Value, line: &[u8]) -> Result<Value> {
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
    let pod = event["pod"].as_str().unwrap();
    let namespace = event["namespace"].as_str().unwrap();
    let container = event["container"].as_str().unwrap();
    symlink(
        "pod/0.log",
        input.join(format!(
            "{pod}_{namespace}_{container}-{}.log",
            "a".repeat(64)
        )),
    )?;
    let collector = start_collector(&input, work.path(), "64M", url, access, secret).await?;
    sleep(Duration::from_secs(1)).await;
    let times = write_event(&path, file, line, rotations).await?;
    // Tail checks rotated files every five seconds. Allow two checks and
    // time for the filters and S3 worker to finish uploading late pieces.
    sleep(Duration::from_secs(16) + 2 * UPLOAD_TIMEOUT).await;
    let days = retention();
    let mut replacements = Vec::new();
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
            } else if namespace == NAMESPACE {
                let time = row["time"].as_str().context("missing CRI time")?;
                let bytes = row["bytes"].as_f64().context("missing replacement bytes")?;
                ensure!(bytes > 0.0 && bytes.fract() == 0.0, "invalid byte count");
                ensure!(
                    times.contains(time) && row == replacement(time, &row["bytes"]),
                    "unexpected application fragment"
                );
                replacements.push(bytes);
            } else {
                let Value::String(text) = row["message"].take() else {
                    anyhow::bail!("missing platform text")
                };
                ensure!(
                    row.get("bytes").is_none()
                        && row["audience"] == "platform"
                        && row["severity"] == "info"
                        && row["namespace"] == namespace
                        && row["pod"] == pod
                        && row["container"] == container
                        && row["cluster"] == CLUSTER
                        && row.get("event_id").is_none(),
                    "unexpected platform fragment"
                );
                pieces.push((
                    row["time"].as_str().context("missing CRI time")?.to_owned(),
                    text,
                ));
            }
            ensure!(
                key.rsplit_once('/').unwrap().0 == prefix(&row, &days),
                "wrong archive prefix"
            );
        }
    }
    pieces.sort_by(|a, b| a.0.cmp(&b.0));
    let sizes: Vec<_> = pieces.iter().map(|(_, s)| s.len()).collect();
    let joined = pieces
        .iter()
        .flat_map(|(_, s)| s.bytes())
        .eq(line.iter().copied());
    let intact = whole == 1 && rows == 1;
    let split = rotations > 0
        && whole == 0
        && if namespace == NAMESPACE {
            !replacements.is_empty()
        } else {
            joined
        };
    ensure!(collector.exit_code().await?.is_none(), "collector exited");
    ensure!(
        intact || split,
        "unexpected archive for {namespace} with {rotations} rotations"
    );
    Ok(json!({
        "namespace":namespace, "rotations":rotations, "event_bytes":line.len(), "whole":whole,
        "piece_bytes":sizes, "join_to_event":joined, "replacement_bytes":replacements
    }))
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn collector_keeps_platform_text_and_omits_application_fragments_on_rotation() -> Result<()> {
    let results = match std::env::var_os("WAMN_RESULTS").filter(|p| !p.is_empty()) {
        Some(path) => path.into(),
        None => tempfile::tempdir()?.keep(),
    };
    fs::create_dir_all(&results)?;
    let mut cases = Vec::new();
    for (pod, namespace, container) in [
        ("identity-test", "platform", "identity"),
        (POD, NAMESPACE, CONTAINER),
    ] {
        let mut event = full_event(namespace == NAMESPACE)?;
        let line = serde_json::to_vec(&event)?;
        event["cluster"] = json!(CLUSTER);
        event["namespace"] = json!(namespace);
        event["pod"] = json!(pod);
        event["container"] = json!(container);
        let run = |n| observe(n, &event, &line);
        let (control, once, twice) = tokio::try_join!(run(0), run(1), run(2))?;
        cases.extend([control, once, twice]);
    }
    let path = results.join("rotation.json");
    fs::write(&path, serde_json::to_vec_pretty(&json!({"cases":cases}))?)?;
    println!("{}", path.display());
    Ok(())
}
