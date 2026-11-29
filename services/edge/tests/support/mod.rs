//! The release bundle of `apps/edge_device` that the edge tests share.
//!
//! Each test process builds the bundle once. `cargo xtask prepare-tests`
//! builds both inputs and prints their variables: `WAMN_EDGE_DEVICE_COMPONENT`
//! is the built `edge_device` component, and `WAMN_INGRESS_COMPONENT` is the
//! route guest, which must match its pin.
//! The fixture uses the release assembler and writes the pinned bundle files.

#![allow(
    dead_code,
    reason = "each test binary uses part of the shared fixtures"
)]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use serde_json::Value;
use wamn_digest::bytes_sha256;
use wamn_edge::read_status;
use wamn_edge_document::RELEASE_MANIFEST_FILE_NAME;
use wamn_edge_document::edge_bundle::{
    BUNDLE_FILE_NAME, BUNDLE_FORMAT, EdgeBundle, EdgeGrants, GRANTS_FILE_NAME, INGRESS_FILE_NAME,
    local_component_path,
};
use wamn_package::PackageCoordinate;
use wamn_release::publish_release::PublishReleaseRequest;
use wamn_release::release_source::{LocalReleaseFiles, assemble_release};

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
    static SOURCE: OnceLock<PathBuf> = OnceLock::new();
    let source = SOURCE.get_or_init(build_bundle);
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

/// Write the bundle from the prepared application and pinned route guest.
fn build_bundle() -> PathBuf {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let package = repository.join("apps/edge_device");
    let ingress = fs::read(prepared("WAMN_INGRESS_COMPONENT")).expect("read the route guest");
    let device = prepared("WAMN_EDGE_DEVICE_COMPONENT");
    let pin = std::fs::read_to_string(repository.join("apps/guests/ingress/ingress.wasm.sha256"))
        .expect("read the ingress pin");
    let ingress_digest = bytes_sha256(&ingress);
    assert_eq!(
        Some(ingress_digest.hex().as_str()),
        pin.split_whitespace().next(),
        "the ingress guest matches its pin"
    );
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("edge-device-bundle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let release = LocalReleaseFiles {
        engine: &wamn_component_admission::ReleaseComponentAdmission,
    };
    let org = ORG.parse().unwrap();
    let project = PROJECT.parse().unwrap();
    let env = ENV.parse().unwrap();
    let admission = release
        .admit(
            &package,
            &"device".parse().unwrap(),
            &device,
            &wamn_registry::project_env_key(&org, &project, &env),
            &["wamn:node", "wamn:postgres"],
        )
        .expect("admit edge_device");
    let request = PublishReleaseRequest {
        org,
        project,
        env,
        packages: vec![
            PackageCoordinate::new(
                admission.package_id().to_owned(),
                admission.package_version().to_owned(),
            )
            .expect("edge_device coordinate"),
        ],
    };
    let published = assemble_release(&request, &[package], std::slice::from_ref(&admission), &[])
        .expect("assemble edge_device");
    let manifest = &published.canonical_bytes;
    let permissions = published
        .manifest
        .attachments
        .values()
        .filter_map(|attachment| {
            published
                .manifest
                .components
                .iter()
                .find(|component| {
                    component.package_id == attachment.package_id
                        && component.descriptor.component == attachment.component
                })
                .and_then(|component| component.descriptor.operations.get(&attachment.operation))
                .expect("attachment names a released operation")
                .registered_operation
                .as_ref()
                .map(ToString::to_string)
        })
        .collect();
    let grants = EdgeGrants {
        roles: [(ROLE.to_owned(), permissions)].into(),
    };
    let grants = serde_json::to_vec(&grants).expect("encode grants");
    let device = fs::read(device).expect("read edge_device");
    assert_eq!(&bytes_sha256(&device), admission.component_digest());
    fs::create_dir(&out).expect("create the bundle directory");
    fs::write(out.join(RELEASE_MANIFEST_FILE_NAME), manifest).expect("write manifest");
    fs::write(out.join(GRANTS_FILE_NAME), &grants).expect("write grants");
    fs::write(out.join(INGRESS_FILE_NAME), &ingress).expect("write the route guest");
    fs::write(
        local_component_path(&out, admission.component_digest()),
        &device,
    )
    .expect("write edge_device");
    let bundle = serde_json::to_vec(&EdgeBundle {
        format: BUNDLE_FORMAT,
        manifest: bytes_sha256(manifest),
        grants: bytes_sha256(&grants),
        ingress: bytes_sha256(&ingress),
    })
    .expect("encode the bundle");
    fs::write(out.join(BUNDLE_FILE_NAME), bundle).expect("write the bundle");
    out
}

/// The path in the variable `name`, which `cargo xtask prepare-tests` prints.
fn prepared(name: &str) -> PathBuf {
    std::env::var_os(name).map_or_else(
        || panic!("{name} is not set: run `eval \"$(cargo xtask prepare-tests)\"`"),
        PathBuf::from,
    )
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
