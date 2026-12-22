//! The device loop reads frames from a pseudo-terminal and stores one request per accepted frame.
//!
//! `support::bundle` copies the committed bundle fixture.

mod support;

use serde_json::{Value, json};
use sqlx::Connection as _;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use std::io::Write as _;
use wamn_app::native_routes::OperationRefusal;
use wamn_edge::read_status;

use support::{Edge, OFFLINE, ROLE, bundle, copy_bundle, pseudo_terminal, write_config};
#[tokio::test]
async fn the_device_refuses_to_start_without_the_operation_grant() {
    let directory = tempfile::tempdir().expect("create the device run directory");
    let digest = copy_bundle(directory.path());
    let (_controller, device) = pseudo_terminal();
    let config = write_config(directory.path(), digest, &device, "ungranted", OFFLINE);
    let config = wamn_edge::EdgeConfig::load(&config).expect("read the device configuration");
    let error = wamn_edge::serve(config)
        .await
        .expect_err("refuse a device role without the operation grant");
    assert!(error.is::<OperationRefusal>(), "{error:#}");
}

/// The device stores one request for each accepted frame and drops long frames.
#[tokio::test(flavor = "multi_thread")]
async fn the_device_stores_one_request_per_accepted_frame() {
    let (directory, digest) = bundle("device");
    let (mut controller, device) = pseudo_terminal();
    let db = directory.join("edge.db");
    let config = write_config(&directory, digest, &device, ROLE, OFFLINE);
    let mut edge = Edge::start(&config).await;
    let before = edge.wait_for(|_| true).await;
    assert!(before["started_at"].is_string(), "{before}");
    {
        let observed = &(before["device"]);
        assert_eq!(observed["dropped_frames"], serde_json::json!(0));
    };
    assert_eq!(before["connections"]["readings"]["waiting"], json!(0));
    controller
        .write_all(b"0123456789ABCDEFGHIJ\n12.5 kg\r\n   \n  13.0 kg\n")
        .expect("send the frames");
    let after = edge
        .wait_for(|state| state["connections"]["readings"]["waiting"] == 2)
        .await;
    {
        let observed = &(after["device"]);
        assert_eq!(observed["dropped_frames"], serde_json::json!(1));
        assert_eq!(observed["failed_calls"], serde_json::json!(1));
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
            .expect("open the stored requests after stop");
    let requests: Vec<(String, i64)> =
        sqlx::query_as("SELECT body, attempts FROM pending_request ORDER BY id")
            .fetch_all(&mut store)
            .await
            .expect("read stored requests");
    let bodies: Vec<Value> = requests
        .iter()
        .map(|(body, attempts)| {
            let body: Value = serde_json::from_str(body).expect("parse a stored request body");
            assert_eq!(*attempts, 0);
            body
        })
        .collect();
    assert_eq!(
        bodies
            .iter()
            .map(|body| body[0]["label"].as_str())
            .collect::<Vec<_>>(),
        [Some("12.5 kg"), Some("13.0 kg")]
    );
    let has_other_claims: bool = sqlx::query_scalar("SELECT EXISTS (SELECT id FROM claim)")
        .fetch_one(&mut store)
        .await
        .expect("read claims without requests");
    assert!(!has_other_claims, "device calls must not create claims");
}

#[tokio::test]
async fn a_missing_connection_refuses_start() {
    let dir = tempfile::tempdir().unwrap();
    let (_input, device) = pseudo_terminal();
    let path = write_config(
        dir.path(),
        copy_bundle(dir.path()),
        &device,
        ROLE,
        &OFFLINE.replace("connection.readings", "connection.other"),
    );
    let config = wamn_edge::EdgeConfig::load(&path).unwrap();
    let error = wamn_edge::serve(config).await.unwrap_err();
    assert!(error.to_string().contains("readings"), "{error:#}");
}

#[tokio::test]
async fn incompatible_or_shared_connections_refuse_start() {
    let dir = tempfile::tempdir().unwrap();
    let (_input, device) = pseudo_terminal();
    let path = write_config(dir.path(), copy_bundle(dir.path()), &device, ROLE, OFFLINE);
    let settings: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for (name, source) in [
        ("platform", "printer"),
        ("platform", "scale-command"),
        ("scale-command", "platform"),
        ("scale-command", "scale"),
    ] {
        let mut invalid = settings.clone();
        invalid["store"]["db"] = dir
            .path()
            .join(format!("{name}-{source}.db"))
            .to_str()
            .unwrap()
            .into();
        if source == "scale" {
            invalid["device"]["connection"] = name.into();
        } else {
            invalid["connection"][name] = settings["connection"][source].clone();
            if source == "scale-command" {
                invalid["connection"][name]["path"] = "/another-port".into();
            }
        }
        std::fs::write(&path, toml::to_string(&invalid).unwrap()).unwrap();
        let error = wamn_edge::serve(wamn_edge::EdgeConfig::load(&path).unwrap())
            .await
            .unwrap_err();
        assert!(error.to_string().contains(name), "{error:#}");
    }
}
