use std::path::Path;
use wamn_digest::bytes_sha256;
use wamn_edge_document::edge_bundle::BUNDLE_FILE_NAME;

/// Copy the prepared bundle into an existing directory and return its digest.
pub fn copy_bundle(directory: &Path) -> wamn_digest::Digest {
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/target/wamn/edge-device");
    for entry in std::fs::read_dir(source).expect("Run `cargo xtask prepare-tests` first.") {
        let entry = entry.expect("read a bundle entry");
        std::fs::copy(entry.path(), directory.join(entry.file_name())).expect("copy a bundle file");
    }
    let bundle = std::fs::read(directory.join(BUNDLE_FILE_NAME)).expect("read the bundle");
    bytes_sha256(&bundle)
}
