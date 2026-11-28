//! The release bundle of `apps/edge_device` that the edge tests share.
//!
//! Each test binary builds the bundle once. `cargo xtask prepare-tests`
//! builds both inputs and prints their variables: `WAMN_EDGE_DEVICE_COMPONENT`
//! is the built `edge_device` component, and `WAMN_INGRESS_COMPONENT` is the
//! route guest, which must match its pin.
//! The fixture uses the release assembler and writes the pinned bundle files.

#![allow(
    dead_code,
    reason = "each test binary uses part of the shared fixtures"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use wamn_digest::bytes_sha256;
use wamn_edge::config::{EdgeConfig, HttpConfig, ReleaseConfig, StoreConfig, TargetConfig};
use wamn_edge::serve::{EdgeHost, serve};
use wamn_edge_document::RELEASE_MANIFEST_FILE_NAME;
use wamn_edge_document::edge_bundle::{
    BUNDLE_FILE_NAME, BUNDLE_FORMAT, COMPONENTS_FILE_NAME, EdgeBundle, EdgeGrants,
    GRANTS_FILE_NAME, INGRESS_FILE_NAME, local_component_path,
};
use wamn_package::PackageCoordinate;
use wamn_release::publish_release::PublishReleaseRequest;
use wamn_release::release_source::LocalReleaseFiles;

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
        engine: &wamn_release::component_admission::ReleaseComponentAdmission,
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
    let assembled = release
        .assemble(&request, &package, &admission)
        .expect("assemble edge_device");
    let manifest = &assembled.published.canonical_bytes;
    let components = serde_json::to_vec(&assembled.components).expect("encode component facts");
    let permissions = assembled
        .published
        .manifest
        .attachments
        .values()
        .filter_map(|attachment| {
            assembled
                .published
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
    fs::write(out.join(COMPONENTS_FILE_NAME), &components).expect("write component facts");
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
        components: bytes_sha256(&components),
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

/// The configuration of the edge over the bundle in `directory`, with no
/// device.
pub fn config(directory: &Path, digest: wamn_digest::Digest) -> EdgeConfig {
    EdgeConfig {
        target: TargetConfig {
            org: ORG.parse().unwrap(),
            project: PROJECT.parse().unwrap(),
            env: ENV.parse().unwrap(),
        },
        release: ReleaseConfig {
            dir: directory.to_owned(),
            digest,
        },
        store: StoreConfig {
            db: directory.join("edge.db"),
        },
        http: HttpConfig {
            route_host: HOST.into(),
            listen: "127.0.0.1:0".parse().expect("address"),
        },
        device: None,
        forward: None,
    }
}

pub async fn start(config: EdgeConfig) -> EdgeHost {
    Box::pin(serve(config))
        .await
        .expect("the edge serves its bundle")
}
