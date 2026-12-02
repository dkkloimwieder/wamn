//! The device loop reads frames from a pseudo-terminal and stores one sample per accepted frame.
//!
//! `support::bundle` copies the committed bundle fixture.

mod support;

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sqlx::Connection as _;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use wamn_app::native_routes::OperationRefusal;
use wamn_digest::Digest;
use wamn_edge::read_status;

use support::{
    ATTACHMENT, ENV, Edge, HOST, ORG, PRINCIPAL, PROJECT, ROLE, bundle, copy_bundle,
    pseudo_terminal,
};

fn write_config(directory: &Path, digest: Digest, device: &Path, role: &str) -> PathBuf {
    let config = directory.join("edge.toml");
    std::fs::write(
        &config,
        format!(
            r#"
[target]
org = "{ORG}"
project = "{PROJECT}"
env = "{ENV}"

[release]
dir = "{dir}"
digest = "{digest}"

[store]
db = "{db}"

[http]
route_host = "{HOST}"
listen = "127.0.0.1:0"

[device]
attachment = "{ATTACHMENT}"
principal = "{PRINCIPAL}"
role = "{role}"

[device.serial]
path = "{device}"
baud = 9600
max_frame = 16
"#,
            dir = directory.display(),
            db = directory.join("edge.db").display(),
            device = device.display(),
        ),
    )
    .expect("write the device configuration");
    config
}

#[tokio::test]
async fn the_device_refuses_to_start_without_the_operation_grant() {
    let directory = tempfile::tempdir().expect("create the device run directory");
    let digest = copy_bundle(directory.path());
    let (_controller, device) = pseudo_terminal();
    let config = write_config(directory.path(), digest, &device, "ungranted");
    let config = wamn_edge::EdgeConfig::load(&config).expect("read the device configuration");
    let error = wamn_edge::serve(config)
        .await
        .expect_err("refuse a device role without the operation grant");
    assert!(error.is::<OperationRefusal>(), "{error:#}");
}

/// The device stores one sample for each accepted frame and drops long frames.
#[tokio::test(flavor = "multi_thread")]
async fn the_device_stores_one_sample_per_accepted_frame() {
    let (directory, digest) = bundle("device");
    let (mut controller, device) = pseudo_terminal();
    let db = directory.join("edge.db");
    let config = write_config(&directory, digest, &device, ROLE);
    let mut edge = Edge::start(&config).await;
    let before = edge.wait_for(|_| true).await;
    assert!(before["started_at"].is_string(), "{before}");
    {
        let observed = &(before["device"]);
        assert_eq!(observed["dropped_frames"], serde_json::json!(0));
    };
    assert_eq!(before["forward"], json!(null), "no forward is configured");
    {
        let observed = &(before["samples"]);
        assert_eq!(observed["pending"], serde_json::json!(0));
        assert!(observed["refused"].as_array().expect("array").is_empty());
    };
    controller
        .write_all(b"0123456789ABCDEFGHIJ\n12.5 kg\r\n   \n  13.0 kg\n")
        .expect("send the frames");
    let after = edge
        .wait_for(|state| state["samples"]["pending"] == 2)
        .await;
    {
        let observed = &(after["device"]);
        assert_eq!(observed["dropped_frames"], serde_json::json!(1));
        assert_eq!(observed["failed_calls"], serde_json::json!(1));
    };
    {
        let observed = &(after["samples"]);
        assert!(observed["refused"].as_array().expect("array").is_empty());
    };
    assert_eq!(after["started_at"], before["started_at"]);
    edge.stop().await;
    assert!(
        read_status(&db).await.is_err(),
        "a stopped edge answers no status"
    );

    let mut store =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&db).read_only(true))
            .await
            .expect("open the stored samples after stop");
    let samples: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT body, captured_at, attempts FROM sample ORDER BY id")
            .fetch_all(&mut store)
            .await
            .expect("read stored samples");
    let bodies: Vec<Value> = samples
        .iter()
        .map(|(body, captured_at, attempts)| {
            let body: Value = serde_json::from_str(body).expect("parse a stored sample body");
            assert_eq!(body["captured_at"].as_str(), Some(captured_at.as_str()));
            assert_eq!(*attempts, 0);
            body
        })
        .collect();
    assert_eq!(
        bodies
            .iter()
            .map(|body| body["frame"].as_str())
            .collect::<Vec<_>>(),
        [Some("12.5 kg"), Some("13.0 kg")]
    );
    let has_other_claims: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT id FROM claim EXCEPT SELECT claim_id FROM sample)",
    )
    .fetch_one(&mut store)
    .await
    .expect("read claims without samples");
    assert!(!has_other_claims, "only claims with samples remain");
}
