//! The files of a release bundle and the document that pins them.
//!
//! The directory holds `edge-release.json`, the canonical serving manifest,
//! `grants.json`, `ingress.wasm`, and `<sha256>.wasm` for each component.
//! The writer copies the pinned ingress guest to `ingress.wasm`.
//! The edge starts this guest separately from the application.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// The bundle file name inside a release bundle directory.
pub const BUNDLE_FILE_NAME: &str = "edge-release.json";
/// The grants file name inside a release bundle directory.
pub const GRANTS_FILE_NAME: &str = "grants.json";
/// The ingress guest file name inside a release bundle directory.
pub const INGRESS_FILE_NAME: &str = "ingress.wasm";
/// The one bundle format that the writer writes and the edge reads.
pub const BUNDLE_FORMAT: u32 = 3;

/// `edge-release.json`: the format and the digest of each pinned file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeBundle {
    pub format: u32,
    pub manifest: wamn_digest::Digest,
    pub grants: wamn_digest::Digest,
    pub ingress: wamn_digest::Digest,
}

/// `grants.json`: the permissions of each role on the device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeGrants {
    pub roles: BTreeMap<String, BTreeSet<String>>,
}

/// Exact local filename for an admitted digest, without path interpretation.
pub fn local_component_path(
    directory: &std::path::Path,
    digest: &wamn_digest::Digest,
) -> std::path::PathBuf {
    directory.join(format!("{}.wasm", digest.hex()))
}
