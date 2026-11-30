//! OCI operations for platform and org installation.

use anyhow::{Context as _, ensure};
use wamn_oci::package_artifact::{image_digest, image_has_tag};

pub(crate) fn require_host_tag(image: &str) -> anyhow::Result<()> {
    ensure!(
        image_has_tag(image).context("parse the host image")?,
        "the host image requires a tag"
    );
    Ok(())
}

pub(crate) fn require_image_digest(image: &str) -> anyhow::Result<()> {
    image_digest(image)
        .with_context(|| format!("invalid OCI image reference {image}"))?
        .context("image requires a SHA-256 digest")?
        .parse::<wamn_digest::Digest>()?;
    Ok(())
}
