use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use k8s_openapi::api::core::v1::Pod;
use kube::api::{AttachParams, ListParams};
use kube::{Api, ResourceExt as _};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::time::{sleep, timeout};

use super::{Cluster, PLATFORM, new_span, scrub_status};
use crate::common::{exec, host};

const FILE: &str = "/var/run/wamn-traces/traces.jsonl";
// The services use the OpenTelemetry SDK's default OTEL_BSP_SCHEDULE_DELAY.
const SDK_BATCH_DELAY: Duration = Duration::from_secs(5);
const MARKER_DEADLINE: Duration = Duration::from_secs(30);

pub(super) struct Position {
    pub(super) pods: Api<Pod>,
    pub(super) pod: String,
    uid: String,
    bytes: u64,
}

pub(super) async fn position(cluster: &Cluster) -> anyhow::Result<Position> {
    let pods = Api::namespaced(cluster.client.clone(), PLATFORM);
    let pod = collector(&pods).await?;
    let mut start = Position {
        pods,
        pod: pod.name_any(),
        uid: pod.metadata.uid.context("the collector pod has no UID")?,
        bytes: 0,
    };
    start.bytes = checked_size(&start.pods, &start).await?;
    check_pod(&start.pods, &start).await?;
    Ok(start)
}

pub(super) async fn save(
    cluster: &Cluster,
    root: &Path,
    start: &Position,
) -> anyhow::Result<PathBuf> {
    let pods = &start.pods;
    sleep(SDK_BATCH_DELAY).await;
    check_ready_collector(pods, start).await?;

    let (marker, span) = new_span("journey capture complete")?;
    post_spans(pods, &start.pod, &[span])
        .await
        .context("send the trace marker")?;

    let path = root.join("traces.jsonl");
    let mut file = BufWriter::new(File::create(&path)?);
    timeout(
        MARKER_DEADLINE,
        read_through_marker(pods, start, &marker, &mut file, &cluster.observer_password),
    )
    .await
    .with_context(|| format!("the trace marker did not appear within {MARKER_DEADLINE:?}"))??;
    file.flush()?;
    Ok(path)
}

pub(super) async fn post_spans(pods: &Api<Pod>, pod: &str, spans: &[Value]) -> anyhow::Result<()> {
    let payload = json!({"resourceSpans": [{"scopeSpans": [{"spans": spans}]}]}).to_string();
    exec(
        pods,
        pod,
        &reader(),
        [
            "wget",
            "-qO",
            "/dev/null",
            "--header",
            "Content-Type: application/json",
            "--post-data",
            &payload,
            "http://127.0.0.1:4318/v1/traces",
        ],
    )
    .await
    .context("post spans to the collector")?;
    Ok(())
}

async fn read_through_marker(
    pods: &Api<Pod>,
    start: &Position,
    marker: &str,
    file: &mut BufWriter<File>,
    password: &str,
) -> anyhow::Result<()> {
    // If the preceding byte is a newline, discard only that byte.
    let mut offset = start.bytes.saturating_sub(1);
    let mut discard_first = start.bytes != 0;
    let mut line = Vec::new();
    loop {
        let size = checked_size(pods, start).await?;
        ensure!(
            size >= offset,
            "the collector trace file shrank during capture"
        );
        if size > offset {
            let before = offset;
            let length = size - before;
            let command = [
                "dd",
                &format!("if={FILE}"),
                "iflag=skip_bytes,count_bytes",
                &format!("skip={offset}"),
                &format!("count={length}"),
                "bs=64k",
            ];
            let mut process = pods
                .exec(&start.pod, command, &reader().stderr(false))
                .await
                .context("read the collector trace file")?;
            let status = process.take_status().context("trace reader status")?;
            let mut stdout = BufReader::new(process.stdout().context("trace reader output")?);
            loop {
                let read = stdout.read_until(b'\n', &mut line).await?;
                if read == 0 {
                    break;
                }
                offset += read as u64;
                if !line.ends_with(b"\n") {
                    continue;
                }
                if discard_first {
                    discard_first = false;
                    line.clear();
                    continue;
                }
                tokio::task::yield_now().await;
                let mut batch: Value =
                    serde_json::from_slice(&line).context("decode OTLP trace batch")?;
                ensure!(
                    batch["resourceSpans"].is_array(),
                    "expected an OTLP trace batch"
                );
                scrub_status(&mut batch, password);
                serde_json::to_writer(&mut *file, &batch)?;
                writeln!(file)?;
                if line
                    .windows(marker.len())
                    .any(|window| window == marker.as_bytes())
                {
                    drop(process);
                    check_ready_collector(pods, start).await?;
                    return Ok(());
                }
                line.clear();
            }
            check_pod(pods, start).await?;
            process.join().await?;
            let status = status
                .await
                .context("the trace reader has no exit status")?;
            ensure!(
                status.status.as_deref() == Some("Success"),
                "read the collector trace file: {}",
                status.message.unwrap_or_default()
            );
            ensure!(
                offset <= size,
                "the trace reader returned more bytes than requested"
            );
            if offset < size {
                eprintln!(
                    "short read of the collector trace file: wanted {length} bytes, received {}",
                    offset - before
                );
            }
        }
        sleep(Duration::from_millis(250)).await;
    }
}

fn reader() -> AttachParams {
    AttachParams::default().container("trace-reader")
}

async fn size(pods: &Api<Pod>, pod: &str) -> anyhow::Result<u64> {
    let size = exec(pods, pod, &reader(), ["stat", "-c", "%s", FILE])
        .await
        .context("read the collector trace file size")?;
    size.trim()
        .parse()
        .context("decode the collector trace file size")
}

async fn checked_size(pods: &Api<Pod>, start: &Position) -> anyhow::Result<u64> {
    check_pod(pods, start).await?;
    let size = size(pods, &start.pod).await;
    if size.is_err() {
        check_pod(pods, start).await?;
    }
    let bytes = size?;
    ensure!(
        bytes >= start.bytes,
        "the collector trace file shrank during the journey"
    );
    Ok(bytes)
}

async fn check_pod(pods: &Api<Pod>, start: &Position) -> anyhow::Result<()> {
    let pod = pods.get_opt(&start.pod).await?;
    ensure!(
        pod.and_then(|pod| pod.metadata.uid).as_deref() == Some(&start.uid),
        "the collector pod changed during the journey"
    );
    Ok(())
}

async fn check_ready_collector(pods: &Api<Pod>, start: &Position) -> anyhow::Result<()> {
    ensure!(
        collector(pods).await?.metadata.uid.as_deref() == Some(&start.uid),
        "the collector pod changed during the journey"
    );
    Ok(())
}

async fn collector(pods: &Api<Pod>) -> anyhow::Result<Pod> {
    let mut ready = pods
        .list(&ListParams::default().labels(
            "app.kubernetes.io/name=opentelemetry-collector,app.kubernetes.io/instance=wamn",
        ))
        .await?
        .items
        .into_iter()
        .filter(host::ready);
    let pod = ready.next().context("find the ready collector pod")?;
    ensure!(
        ready.next().is_none(),
        "more than one collector pod is ready"
    );
    Ok(pod)
}
