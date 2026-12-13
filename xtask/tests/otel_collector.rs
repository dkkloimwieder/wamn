//! Validate the deployed configuration and replay a span through its transform.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use testcontainers::{CopyTargetOptions, ImageExt as _, core::WaitFor, runners::AsyncRunner as _};
use wamn_http_client::HttpClient;
use wamn_test_infrastructure::containers::{
    PLATFORM_CHART, pinned_image, publish_on_loopback, render_platform_with,
};

fn deployed_collector() -> anyhow::Result<Vec<Value>> {
    let chart = Path::new(PLATFORM_CHART);
    let values = serde_saphyr::from_slice(&fs::read(chart.join("values-gcp.yaml"))?)?;
    render_platform_with(values, &[])
}

fn find<'a>(documents: &'a [Value], type_: &str, name: &str) -> &'a Value {
    documents
        .iter()
        .find(|document| document["kind"] == type_ && document["metadata"]["name"] == name)
        .unwrap_or_else(|| panic!("no {type_} {name}"))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm, bin:docker"]
async fn pinned_collector_validates_configuration_and_exports_integer_status() -> anyhow::Result<()>
{
    let manifest = deployed_collector()?;
    let pod = &find(&manifest, "Deployment", "otel-collector")["spec"]["template"]["spec"];
    let container = &pod["containers"][0];
    let image = container["image"]
        .as_str()
        .expect("the container names an image");
    let security = &pod["securityContext"];
    let uid = security["runAsUser"].as_u64().expect("the pod sets a UID");
    let gid = security["runAsGroup"]
        .as_u64()
        .expect("the pod sets a group ID");
    let configuration = find(&manifest, "ConfigMap", "otel-collector")["data"]["relay"]
        .as_str()
        .expect("the ConfigMap holds config.yaml");
    let values = container["env"].as_array().unwrap();

    let directory =
        std::env::temp_dir().join(format!("wamn-otel-collector-{}", std::process::id()));
    fs::create_dir_all(&directory).expect("create the configuration directory");
    fs::write(directory.join("config.yaml"), configuration).expect("write the configuration");
    // The deployed UID needs access independent of the host umask.
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755))
        .expect("make the configuration directory traversable by the image user");
    fs::set_permissions(
        directory.join("config.yaml"),
        fs::Permissions::from_mode(0o644),
    )
    .expect("make the configuration readable by the image user");
    let mut docker = Command::new("docker");
    docker
        .args(["run", "--rm", "--user"])
        .arg(format!("{uid}:{gid}"))
        .arg("-v")
        .arg(format!("{}:/configuration:ro", directory.display()));
    for variable in values {
        let value = variable["value"].as_str().or_else(|| {
            let reference = &variable["valueFrom"]["configMapKeyRef"];
            find(&manifest, "ConfigMap", reference["name"].as_str()?)["data"]
                [reference["key"].as_str()?]
            .as_str()
        });
        if let (Some(name), Some(value)) = (variable["name"].as_str(), value) {
            docker.arg("-e").arg(format!("{name}={value}"));
        }
    }
    let output = docker
        .args([image, "validate", "--config=/configuration/config.yaml"])
        .output()
        .expect("run docker");
    fs::remove_dir_all(&directory).expect("remove the configuration directory");
    assert!(
        output.status.success(),
        "validate refused the configuration:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    replay_status(image, uid, gid, configuration).await
}

async fn replay_status(image: &str, uid: u64, gid: u64, configuration: &str) -> anyhow::Result<()> {
    // Keep the deployed transform and replace external inputs and outputs.
    let relay: Value = serde_saphyr::from_str(configuration)?;
    let output = "/span.json";
    let replay = json!({
        "receivers": {"otlp": {"protocols": {"http": {"endpoint": "0.0.0.0:4318"}}}},
        "processors": {"transform": relay["processors"]["transform"]},
        "exporters": {"file": {"path": output}},
        "service": {"pipelines": {"traces": {
            "receivers": ["otlp"], "processors": ["transform"], "exporters": ["file"]
        }}}
    });
    let collector =
        pinned_image(image)?.with_wait_for(WaitFor::message_on_stderr("Everything is ready"));
    let collector = publish_on_loopback(collector, 4318)
        .with_user(format!("{uid}:{gid}"))
        .with_copy_to(
            CopyTargetOptions::new(output).with_mode(0o666),
            Vec::<u8>::new(),
        )
        .with_copy_to("/replay.yaml", serde_json::to_vec(&replay)?)
        .with_cmd(["--config=/replay.yaml"])
        .start()
        .await?;
    let port = collector.get_host_port_ipv4(4318).await?;
    let status = "http.response.status_code";
    let span = json!({
        "name": "GET",
        "traceId": "0123456789abcdef0123456789abcdef",
        "spanId": "0123456789abcdef",
        "attributes": [{"key": status, "value": {"stringValue": "200"}}]
    });
    let response = HttpClient::shared()?
        .post(format!("http://127.0.0.1:{port}/v1/traces"))
        .json(&json!({"resourceSpans": [{"scopeSpans": [{"spans": [span]}]}]}))
        .send()
        .await?;
    assert!(response.status().is_success());
    collector.stop().await?;
    let bytes = collector.copy_file_from(output, Vec::<u8>::new()).await?;
    let exported: Value = serde_json::from_slice(&bytes)?;
    let attributes = &exported["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["attributes"];
    let code = &attributes
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["key"] == status)
        .unwrap()["value"]["intValue"];
    assert!(code == 200 || code == "200");
    Ok(())
}
