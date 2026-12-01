//! The committed device guest matches the prepared application build.

use std::path::Path;

use wamn_digest::bytes_sha256;
use wamn_edge_document::edge_bundle::local_component_path;
use wamn_edge_document::{RELEASE_MANIFEST_FILE_NAME, ServingManifest};

#[test]
fn the_committed_device_guest_matches_the_prepared_build() {
    let edge = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture = edge.join("tests/fixtures/edge-device");
    let manifest =
        std::fs::read(fixture.join(RELEASE_MANIFEST_FILE_NAME)).expect("read the fixture manifest");
    let manifest =
        ServingManifest::from_canonical_bytes(&manifest).expect("admit the fixture manifest");
    let device = manifest
        .manifest()
        .components
        .iter()
        .find(|component| {
            component.package_id.as_str() == "edge_device"
                && component.descriptor.component.as_str() == "device"
        })
        .expect("the fixture contains the device guest");
    let committed = local_component_path(&fixture, &device.descriptor.component_digest);
    let prepared = edge
        .join("../../apps/target/wamn")
        .join(device.package_id.as_str())
        .join("components")
        .join(format!("{}.wasm", device.descriptor.component));

    let committed = std::fs::read(committed).expect("read the committed device guest");
    let prepared = std::fs::read(&prepared).unwrap_or_else(|error| {
        panic!(
            "read {} ({error}). Run `cargo xtask prepare-tests` first.",
            prepared.display()
        );
    });
    assert_eq!(
        bytes_sha256(&committed),
        bytes_sha256(&prepared),
        "the committed device guest differs from the prepared build"
    );
}
