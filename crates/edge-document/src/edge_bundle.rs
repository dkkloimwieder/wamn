//! The files of a release bundle and the document that pins them.
//!
//! The directory holds `edge-release.json`, the canonical serving manifest,
//! `grants.json`, and `<sha256>.wasm` for each component.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use wamn_package::{
    ComponentConnection, ComponentConnectionAlias, ComponentConnectionType, PackageName,
    canonical_name::CanonicalName,
};

/// The bundle file name inside a release bundle directory.
pub const BUNDLE_FILE_NAME: &str = "edge-release.json";
/// The grants file name inside a release bundle directory.
pub const GRANTS_FILE_NAME: &str = "grants.json";
/// The bundle format that the edge accepts.
pub const BUNDLE_FORMAT: u32 = 4;

/// `edge-release.json`: the format and the digest of each pinned file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeBundle {
    pub format: u32,
    pub manifest: wamn_digest::Digest,
    pub grants: wamn_digest::Digest,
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

/// Resolve the static alias and read-only flag before looking up device settings.
pub fn connection_binding<'a>(
    package: &PackageName,
    requirement: &'a ComponentConnection,
    loop_connection: Option<&str>,
) -> Result<(&'a CanonicalName, bool), String> {
    let name = match &requirement.store_alias {
        ComponentConnectionAlias::Name(name) => name,
        ComponentConnectionAlias::Configuration { parameter } => {
            return Err(format!("configured connection {parameter} is unsupported"));
        }
    };
    if loop_connection == Some(name.as_str()) {
        return Err(format!("connection {name} is reserved for the device loop"));
    }
    let read_only = requirement
        .mode
        .read_only(package, name)
        .ok_or_else(|| format!("invalid mode for connection {name}"))?;
    if requirement.requirement_type == ComponentConnectionType::Device && read_only {
        return Err(format!("device connection {name} requires mode write"));
    }
    Ok((name, read_only))
}
