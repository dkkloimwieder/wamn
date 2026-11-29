//! Digest-verified supply of admitted component bytes.
//!
//! The edge reads local component files and verifies their admitted digests.

use std::path::PathBuf;

use anyhow::Context as _;
use wamn_digest::{Digest, bytes_sha256};
use wamn_edge_document::edge_bundle::local_component_path;

/// Digest-addressed local files, read through the same component validation.
#[derive(Debug, Clone)]
pub struct LocalComponentSource {
    directory: PathBuf,
}

impl LocalComponentSource {
    /// Read digest-addressed local files under `directory`.
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// Read and verify the component bytes by digest.
    pub async fn pull_verified(&self, digest: &Digest) -> anyhow::Result<Vec<u8>> {
        let path = local_component_path(&self.directory, digest);
        let bytes = tokio::fs::read(&path)
            .await
            .with_context(|| format!("read component {}", path.display()))?;
        let actual = bytes_sha256(&bytes);
        anyhow::ensure!(
            actual == *digest,
            "component {} has digest {actual}, and the manifest pins {digest}",
            path.display()
        );
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_source_accepts_exact_bytes_and_refuses_changed_or_missing_files() {
        let root = std::env::temp_dir().join(format!("wamn-local-artifact-{}", std::process::id()));
        std::fs::create_dir(&root).expect("create owned local artifact fixture");
        let bytes = b"admitted-local-component";
        let digest = bytes_sha256(bytes);
        let path = local_component_path(&root, &digest);
        std::fs::write(&path, bytes).unwrap();
        let source = LocalComponentSource::new(root);
        assert_eq!(source.pull_verified(&digest).await.unwrap(), bytes);
        std::fs::write(&path, b"changed-local-component").unwrap();
        assert!(source.pull_verified(&digest).await.is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(source.pull_verified(&digest).await.is_err());
        std::fs::remove_dir(&source.directory).unwrap();
    }
}
