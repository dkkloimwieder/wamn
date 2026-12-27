//! A release bundle loaded from a directory, and every refusal of one.

use crate::config::TargetConfig;
use crate::serving_context::ReleaseTarget;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use tempfile::TempDir;
use wamn_edge_document::RELEASE_MANIFEST_FILE_NAME;
use wamn_edge_document::SERVING_MANIFEST_FORMAT_VERSION;
use wamn_edge_document::ServingComponent;
use wamn_edge_document::ServingManifest;
use wamn_edge_document::ServingRelease;
use wamn_edge_document::edge_bundle::GRANTS_FILE_NAME;
use wamn_edge_document::edge_bundle::{BUNDLE_FILE_NAME, BUNDLE_FORMAT};
use wamn_package::PackageCoordinate;

use super::EdgeRelease;
use serde_json::json;
use wamn_component_policy::{
    AdmittedComponent, AdmittedComponentOperation, ComponentDescriptor, ComponentPackageCoordinate,
};
use wamn_digest::bytes_sha256;

const PROJECT_ENV_KEY: &str = "t1--edge--scale";
const PACKAGE: &str = "scale";
const VERSION: &str = "1.0.0";
const COMPONENT: &str = "device";
const PERMISSION: &str = "scale:device/record@1.0.0";
/// A registered export is keyed by its permission identity.
const OPERATION: &str = PERMISSION;
const BODY: &[u8] = b"the device component bytes";

fn manifest() -> ServingManifest {
    ServingManifest {
        format_version: SERVING_MANIFEST_FORMAT_VERSION,
        release: ServingRelease {
            packages: BTreeSet::from([PackageCoordinate::new(
                PACKAGE.parse().unwrap(),
                VERSION.parse().unwrap(),
            )]),
        },
        components: BTreeSet::from([ServingComponent {
            package_id: PACKAGE.parse().unwrap(),
            descriptor: ComponentDescriptor::new(fact(), Vec::new()),
        }]),
        routes: BTreeSet::new(),
        attachments: BTreeMap::new(),
        host_routes: BTreeSet::new(),
    }
}

fn fact() -> AdmittedComponent {
    AdmittedComponent {
        target: ComponentPackageCoordinate {
            project_env_key: PROJECT_ENV_KEY.parse().unwrap(),
            package_id: PACKAGE.parse().unwrap(),
            package_version: VERSION.parse().unwrap(),
        },
        component: COMPONENT.parse().unwrap(),
        interface_version: "0.1".parse().unwrap(),
        operations: BTreeMap::from([(
            OPERATION.parse().unwrap(),
            AdmittedComponentOperation {
                registered_operation: Some(PERMISSION.parse().unwrap()),
                committed_result_schema: None,
                host_transaction: false,
                input_ports: Vec::new(),
                output_ports: Vec::new(),
                parameters: Vec::new(),
            },
        )]),
        component_digest: bytes_sha256(BODY),
        imports: Vec::new(),
        imports_fingerprint: wamn_digest::canonical_json_sha256(&serde_json::json!([])),
        effects: Vec::new(),
    }
}

/// The files of one bundle, written as given, with a bundle that pins them.
struct Bundle {
    manifest: Vec<u8>,
    grants: Vec<u8>,
    body: Vec<u8>,
}

impl Bundle {
    fn valid() -> Self {
        Self {
            manifest: manifest().canonical_bytes(),
            grants: serde_json::to_vec(&json!({"roles": {"operator": [PERMISSION]}}))
                .expect("grants"),
            body: BODY.to_vec(),
        }
    }

    /// Write the files into a new directory and return it with the bundle digest.
    fn write(&self) -> (TempDir, wamn_digest::Digest) {
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .expect("create the bundle directory");
        let bundle = serde_json::to_vec(&json!({
            "format": BUNDLE_FORMAT,
            "manifest": bytes_sha256(&self.manifest),
            "grants": bytes_sha256(&self.grants),
        }))
        .expect("bundle");
        write(directory.path(), RELEASE_MANIFEST_FILE_NAME, &self.manifest);
        write(directory.path(), GRANTS_FILE_NAME, &self.grants);
        let tag = bytes_sha256(BODY);
        let tag = tag.hex();
        write(directory.path(), &format!("{tag}.wasm"), &self.body);
        write(directory.path(), BUNDLE_FILE_NAME, &bundle);
        (directory, bytes_sha256(&bundle))
    }
}

fn write(directory: &Path, name: &str, bytes: &[u8]) {
    std::fs::write(directory.join(name), bytes).expect("write a bundle file");
}

/// The target of the device `t1/scale/edge`, from its configuration.
fn target() -> ReleaseTarget {
    TargetConfig {
        org: "t1".parse().unwrap(),
        project: PACKAGE.parse().unwrap(),
        env: "edge".parse().unwrap(),
    }
    .release_target()
}

async fn refused(directory: &Path, digest: &wamn_digest::Digest) -> bool {
    EdgeRelease::load(directory, digest, target())
        .await
        .is_err()
}

#[tokio::test]
async fn a_pinned_bundle_loads_and_grants_permissions_by_role() {
    let bundle = Bundle::valid();
    let (directory, digest) = bundle.write();
    let release = EdgeRelease::load(directory.path(), &digest, target())
        .await
        .expect("load");
    assert_eq!(release.bundle_digest(), &digest);
    assert_eq!(
        release.release().admitted_manifest.digest(),
        &bytes_sha256(&bundle.manifest)
    );
    assert_eq!(release.components().as_ref(), [fact()]);
    assert_eq!(
        release.grants().permissions(&["operator", "viewer"]),
        BTreeSet::from([PERMISSION.to_owned()])
    );
    assert!(release.grants().permissions(&["viewer"]).is_empty());
}

#[tokio::test]
async fn a_changed_file_does_not_match_its_pin() {
    let (directory, digest) = Bundle::valid().write();
    for entry in std::fs::read_dir(directory.path()).expect("read the bundle directory") {
        let path = entry.expect("read a bundle entry").path();
        let mut bytes = std::fs::read(&path).expect("read the pinned file");
        bytes.push(b' ');
        std::fs::write(&path, &bytes).expect("change the pinned file");
        assert!(
            refused(directory.path(), &digest).await,
            "{}",
            path.display()
        );
        bytes.pop();
        std::fs::write(&path, bytes).expect("restore the pinned file");
    }
}

#[tokio::test]
async fn grants_name_only_permissions_the_release_requires() {
    for grants in [
        json!({"roles": {"operator": ["scale:device/other@1.0.0"]}}),
        json!({"roles": {"Operator": [PERMISSION]}}),
        json!({"roles": {"operator": [PERMISSION]}, "revoked": []}),
    ] {
        let bundle = Bundle {
            grants: serde_json::to_vec(&grants).expect("grants"),
            ..Bundle::valid()
        };
        let (directory, digest) = bundle.write();
        assert!(refused(directory.path(), &digest).await, "{grants}");
    }
}

#[tokio::test]
async fn a_previous_bundle_format_is_refused_even_with_current_files() {
    let (directory, _) = Bundle::valid().write();
    let path = directory.path().join(BUNDLE_FILE_NAME);
    let mut bundle: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    bundle["format"] = json!(BUNDLE_FORMAT - 1);
    let bytes = serde_json::to_vec(&bundle).unwrap();
    std::fs::write(path, &bytes).unwrap();
    assert!(refused(directory.path(), &bytes_sha256(&bytes)).await);
}

#[tokio::test]
async fn the_prepared_device_bundle_loads() {
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/target/wamn/edge-device");
    let bytes = std::fs::read(directory.join(BUNDLE_FILE_NAME))
        .expect("Run `cargo xtask prepare-tests` first.");
    EdgeRelease::load(&directory, &bytes_sha256(&bytes), target())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_component_that_publishes_needs_the_platform() {
    let import = "wamn:topic/publisher@0.1.0".to_owned();
    let mut fact = fact();
    fact.imports_fingerprint = wamn_digest::canonical_json_sha256(&json!([import]));
    fact.effects = vec![wamn_component_policy::AdmittedComponentEffect {
        package: "wamn:topic".parse().unwrap(),
        interfaces: vec![import.clone()],
    }];
    fact.imports = vec![import];
    let mut manifest = manifest();
    manifest.components = BTreeSet::from([ServingComponent {
        package_id: PACKAGE.parse().unwrap(),
        descriptor: ComponentDescriptor::new(fact, Vec::new()),
    }]);
    let bundle = Bundle {
        manifest: manifest.canonical_bytes(),
        ..Bundle::valid()
    };
    let (directory, digest) = bundle.write();
    let config = toml::from_str(&format!(
        r#"
[target]
org = "t1"
project = "{PACKAGE}"
env = "edge"
[release]
dir = "{directory}"
digest = "{digest}"
[store]
db = "{directory}/edge.db"
"#,
        directory = directory.path().display()
    ))
    .unwrap();
    let error = crate::serve(config).await.unwrap_err().to_string();
    assert!(
        error.contains(COMPONENT) && error.contains("[platform]"),
        "{error}"
    );
}
