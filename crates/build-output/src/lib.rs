//! Package build output paths and completion markers.

use std::path::{Path, PathBuf};

pub mod fingerprint;
mod output;

pub use output::{PACKAGE_DIRECTORIES, is_input_path, output_root, package_workspace, source_root};

/// The manifest file an author writes.
pub const AUTHORED_MANIFEST: &str = "wamn.k";
/// The compiled manifest path in a package artifact.
pub const COMPILED_MANIFEST: &str = "generated/wamn.json";
/// The compiled manifest file name in the package's [`output_root`].
pub const COMPILED_MANIFEST_NAME: &str = COMPILED_MANIFEST.split_at("generated/".len()).1;

/// Whether the package authors its manifest in `wamn.k`.
#[must_use]
pub fn is_authored(package_root: &Path) -> bool {
    package_root.join(AUTHORED_MANIFEST).is_file()
}

/// The compiled manifest in the package's [`output_root`].
#[must_use]
pub fn package_manifest_path(package_root: &Path) -> PathBuf {
    output_root(package_root).join(COMPILED_MANIFEST_NAME)
}

/// Component directory in a package build.
pub const COMPONENTS_DIRECTORY: &str = "components";

/// Relative component artifact path shared by builds and their consumers.
pub fn component_path(name: &str) -> PathBuf {
    Path::new(COMPONENTS_DIRECTORY).join(format!("{name}.wasm"))
}
