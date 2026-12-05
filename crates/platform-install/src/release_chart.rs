//! Platform chart image selection and registry addresses.

pub mod bundle;
#[cfg(test)]
mod test_util;

use crate::platform_registry::require_host_tag;
use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use wamn_digest::Digest;

/// The publishing address of a registry and the address that pods use.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PodRegistry {
    pub publishing: String,
    pub address: String,
}

/// Replace the publishing authority with the registry address that pods use.
pub fn pod_registry_reference<'a>(
    reference: &'a str,
    pod_registry: Option<&PodRegistry>,
) -> Cow<'a, str> {
    let (scheme, name) = match reference.strip_prefix("oci://") {
        Some(name) => ("oci://", name),
        None => ("", reference),
    };
    let authority = name.split('/').next().unwrap_or(name);
    if let Some(pod_registry) = pod_registry
        && authority == pod_registry.publishing
        && authority != pod_registry.address
    {
        let path = &name[authority.len()..];
        return Cow::Owned(format!("{scheme}{}{path}", pod_registry.address));
    }
    Cow::Borrowed(reference)
}

/// Use HTTP for a loopback registry and its address inside the cluster.
pub fn registry_uses_http(reference: &str, pod_registry: Option<&PodRegistry>) -> bool {
    let name = reference.strip_prefix("oci://").unwrap_or(reference);
    let authority = name.split('/').next().unwrap_or(name);
    let publishing = pod_registry
        .filter(|registry| authority == registry.address)
        .map_or(authority, |registry| registry.publishing.as_str());
    wamn_registry::registry_is_loopback(publishing)
}

/// Read the digest from an immutable OCI chart reference.
///
/// # Errors
/// Returns an error if the reference lacks a repository or a valid digest.
pub fn oci_chart_digest(reference: &str) -> anyhow::Result<Digest> {
    let (_, digest) = reference
        .strip_prefix("oci://")
        .and_then(|reference| reference.rsplit_once('@'))
        .filter(|(repository, _)| !repository.is_empty())
        .context("chart requires an OCI repository and an immutable digest")?;
    digest.parse().context("invalid OCI chart digest")
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageSet {
    /// `<repository>:<tag>@sha256:<hex>`.
    pub host: String,
    /// `<repository>@sha256:<hex>`.
    pub ingress: String,
    /// `<repository>@sha256:<hex>`.
    pub workflow: String,
}

/// Read the platform version from `Chart.yaml` in the release chart directory.
pub fn chart_version(chart: &Path) -> anyhow::Result<String> {
    read_platform_version(&chart.join("Chart.yaml"))
}

/// Read the platform version from the release chart's top-level version.
///
/// # Errors
///
/// Returns an error naming the path if the chart cannot be read or decoded.
pub fn read_platform_version(path: &Path) -> anyhow::Result<String> {
    #[derive(Deserialize)]
    struct Chart {
        version: String,
    }

    let source = std::fs::read_to_string(path)
        .with_context(|| format!("read platform chart {}", path.display()))?;
    let chart: Chart = serde_saphyr::from_str(&source).with_context(|| {
        format!(
            "read top-level version from platform chart {}",
            path.display()
        )
    })?;
    anyhow::ensure!(
        !chart.version.trim().is_empty(),
        "platform chart {} has an empty version",
        path.display()
    );
    Ok(chart.version)
}

/// Copy `chart` to `out` with the image set written into its defaults.
/// Host runtime defaults belong to the environment chart.
pub fn stamp(chart: &Path, set: &ImageSet, out: &Path) -> anyhow::Result<PathBuf> {
    require_host_tag(&set.host)?;
    let pinned = [("ingress", &set.ingress), ("workflow", &set.workflow)];
    for (name, image) in pinned {
        ensure!(
            image.contains("@sha256:"),
            "the {name} image {image} is not pinned by digest"
        );
    }
    let path = chart.join("values.yaml");
    let stamped = stamp_values(
        &std::fs::read(&path).with_context(|| format!("read {}", path.display()))?,
        set,
    )?;
    copy_dir(chart, out)?;
    let path = out.join("values.yaml");
    std::fs::write(&path, stamped).with_context(|| format!("write {}", path.display()))?;
    Ok(out.to_owned())
}

fn stamp_values(source: &[u8], set: &ImageSet) -> anyhow::Result<String> {
    let mut values: Value = serde_saphyr::from_slice_with_options(
        source,
        serde_saphyr::options! { with_snippet: false, legacy_octal_numbers: true },
    )
    .map_err(|_| anyhow::anyhow!("parse the chart's default values"))?;
    let platform = &mut values["platform"];
    platform["host"]["image"] = set.host.clone().into();
    platform["roles"]["ingress"]["image"] = set.ingress.clone().into();
    platform["workflow"]["image"] = set.workflow.clone().into();
    // Quote strings regardless of which scalar types the Helm reader infers.
    Ok(serde_saphyr::to_string_with_options(
        &values,
        serde_saphyr::ser_options! { quote_all: true },
    )?)
}

fn copy_dir(from: &Path, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("create {}", to.display()))?;
    for entry in std::fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)
                .with_context(|| format!("copy {}", entry.path().display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_preserves_values_from_merges_and_aliases() -> anyhow::Result<()> {
        let source = br"
defaults: &defaults
  mode: '0400'
  image: &original |-
    old
platform:
  host:
    <<: *defaults
    image: *original
  roles:
    ingress: {image: *original}
  workflow: {image: *original}
unchanged: *original
strings: ['0400', '1_000', 'yes', 'on', '1e3', '0x1F', '~', 'null', '']
";
        let set = ImageSet {
            host: "host:tag".into(),
            ingress: "ingress:tag".into(),
            workflow: "workflow:tag".into(),
        };
        let output = stamp_values(source, &set)?;
        let values: Value = serde_saphyr::from_str(&output)?;
        let mut expected: Value = serde_saphyr::from_slice(source)?;
        expected["platform"]["host"]["image"] = set.host.into();
        expected["platform"]["roles"]["ingress"]["image"] = set.ingress.into();
        expected["platform"]["workflow"]["image"] = set.workflow.into();
        assert_eq!(values, expected);
        Ok(())
    }
}
