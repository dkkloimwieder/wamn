//! Render local Helm charts for tests.

use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use serde::Deserialize as _;
use serde_json::Value;
use tokio::{io::AsyncWriteExt as _, process::Command, time::timeout};

const COMMAND_DEADLINE: Duration = Duration::from_mins(2);

/// Render a local chart at the version in `entry` and return its objects.
///
/// # Errors
///
/// Returns an error if the input is invalid, Helm fails or times out, or the YAML is invalid.
pub fn template(entry: &Value, show_only: &[&str]) -> anyhow::Result<Vec<Value>> {
    template_with_values(entry, &serde_json::to_vec(&entry["values"])?, show_only)
}

pub(crate) fn template_with_values(
    entry: &Value,
    values: &[u8],
    show_only: &[&str],
) -> anyhow::Result<Vec<Value>> {
    // Callers use this function with and without a Tokio runtime.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(render(entry, values, show_only))
            })
            .join()
            .expect("Helm render thread panicked")
    })
}

async fn render(entry: &Value, values: &[u8], show_only: &[&str]) -> anyhow::Result<Vec<Value>> {
    let chart = entry
        .get("render_chart")
        .unwrap_or(&entry["chart"])
        .as_str()
        .context("local chart reference")?;
    ensure!(
        Path::new(chart).exists(),
        "local chart {chart} is missing; rendering cannot fetch a chart"
    );
    let mut show = Command::new("helm");
    show.args(["show", "chart", chart]);
    let shown = output(&mut show, None)
        .await
        .with_context(|| format!("read local Helm chart {chart}"))?;
    ensure!(shown.status.success(), "read local chart {chart}");
    let metadata: Value = serde_yaml::from_slice(&shown.stdout)?;
    ensure!(
        metadata["version"] == entry["version"],
        "chart {chart} version {} does not match pinned {}",
        metadata["version"],
        entry["version"]
    );
    let name = entry["name"].as_str().context("chart release name")?;
    let namespace = entry["namespace"].as_str().context("chart namespace")?;
    let mut command = Command::new("helm");
    command.args(["template", name, chart, "--namespace", namespace, "-f", "-"]);
    if let Some(versions) = entry.get("api_versions") {
        for version in versions.as_array().context("chart API versions")? {
            command.args([
                "--api-versions",
                version.as_str().context("chart API version")?,
            ]);
        }
    }
    for template in show_only {
        command.args(["--show-only", template]);
    }
    let output = output(&mut command, Some(values))
        .await
        .with_context(|| format!("render local Helm chart {chart}"))?;
    ensure!(
        output.status.success(),
        "helm template {chart}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_yaml::Deserializer::from_slice(&output.stdout)
        .map(Value::deserialize)
        .filter_map(|value| match value {
            Ok(value) if value.is_null() => None,
            value => Some(value.map_err(Into::into)),
        })
        .collect()
}

async fn output(command: &mut Command, input: Option<&[u8]>) -> anyhow::Result<Output> {
    timeout(COMMAND_DEADLINE, async {
        let mut child = command
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(input) = input {
            let mut stdin = child.stdin.take().context("Helm stdin")?;
            let write = async move { stdin.write_all(input).await };
            let ((), output) = tokio::try_join!(write, child.wait_with_output())?;
            Ok(output)
        } else {
            Ok(child.wait_with_output().await?)
        }
    })
    .await
    .context("Helm process deadline elapsed")?
}
