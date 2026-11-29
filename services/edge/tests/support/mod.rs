//! Shared fixtures for tests that run the edge.

#![allow(
    dead_code,
    reason = "each test binary uses part of the shared fixtures"
)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use serde_json::Value;
use wamn_digest::bytes_sha256;
use wamn_edge::read_status;
use wamn_edge_document::edge_bundle::BUNDLE_FILE_NAME;

pub const PACKAGE: &str = "edge_device";
/// A registered export is keyed by its permission identity.
pub const OPERATION: &str = "edge-device:sample/read@2.1.0";
pub const ATTACHMENT: &str = "sample-read-http";
/// The built-in role that holds every served operation.
pub const ROLE: &str = "admin";
/// The route host of the release.
pub const HOST: &str = "receiving.localhost";
pub const PATH: &str = "/sample/read";
pub const ORG: &str = "org-a";
pub const PRINCIPAL: &str = "0b5c7f3e-9a41-4d2e-8f6a-1c2d3e4f5a6b";
/// The project and environment of the release.
pub const PROJECT: &str = "plant";
pub const ENV: &str = "edge";

/// Copy the bundle into a directory named for the test and
/// return the directory with the bundle digest. The directory lies under the
/// system temporary directory, not the target directory, so the edge's
/// `status.sock` in it stays within the Unix socket path limit (wamn-xvk3e).
pub fn bundle(test: &str) -> (PathBuf, wamn_digest::Digest) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/edge-device");
    let directory = std::env::temp_dir().join(format!("edge-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("create the bundle directory");
    for entry in std::fs::read_dir(source).expect("read the bundle directory") {
        let entry = entry.expect("read a bundle entry");
        std::fs::copy(entry.path(), directory.join(entry.file_name())).expect("copy a bundle file");
    }
    let bundle = std::fs::read(directory.join(BUNDLE_FILE_NAME)).expect("read the bundle");
    (directory, bytes_sha256(&bundle))
}

/// The longest wait for one step of the child.
pub const STEP: Duration = Duration::from_secs(60);

/// A pseudo-terminal pair: the controller that the test writes, and the path
/// of the device that the edge reads.
pub fn pseudo_terminal() -> (File, PathBuf) {
    let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
        .expect("open a pseudo-terminal");
    grantpt(&controller).expect("grant the device");
    unlockpt(&controller).expect("unlock the device");
    let device = ptsname(&controller, Vec::new())
        .expect("name the device")
        .into_string()
        .expect("the device name is UTF-8");
    (File::from(controller), PathBuf::from(device))
}

/// The running edge, observed through its status interface.
pub struct Edge {
    child: Child,
    db: PathBuf,
}

impl Edge {
    pub async fn start(config: &Path) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_wamn-edge"))
            .arg("--config")
            .arg(config)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start wamn-edge");
        let mut edge = Self {
            child,
            db: config
                .parent()
                .expect("configuration directory")
                .join("edge.db"),
        };
        edge.wait_for(|_| true).await;
        edge
    }

    pub async fn wait_for(&mut self, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + STEP;
        loop {
            assert!(
                self.child.try_wait().expect("read child status").is_none(),
                "edge exited before reaching the requested state"
            );
            if let Ok(Ok(value)) = tokio::time::timeout(
                deadline.saturating_duration_since(Instant::now()),
                read_status(&self.db),
            )
            .await
                && done(&value)
            {
                return value;
            }
            assert!(
                Instant::now() < deadline,
                "edge did not reach the requested state"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Ask the edge to stop and wait for it to close the run-state file.
    pub async fn stop(mut self) {
        kill_process(Pid::from_child(&self.child), Signal::INT).expect("interrupt wamn-edge");
        let deadline = Instant::now() + STEP;
        loop {
            if let Some(status) = self.child.try_wait().expect("read child status") {
                assert!(status.success(), "the edge exited with {status}");
                return;
            }
            assert!(Instant::now() < deadline, "the edge did not stop");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Stop the child as a power loss stops the device.
    pub fn kill(mut self) {
        self.child.kill().expect("kill wamn-edge");
        self.child.wait().expect("reap wamn-edge");
    }
}

impl Drop for Edge {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
