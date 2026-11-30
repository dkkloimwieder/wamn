//! `wamn inspect` and `wamn diff`: read layer 0 of pushed package artifacts
//! (docs/operations/building.md#reading-a-pushed-package).
//!
//! Layer 0 of a package artifact is the canonical `wamn.json` of the package.
//! Both verbs take a full package artifact digest or the tag
//! `<package_id>-<version>` and pull the artifact from the registry only,
//! through `wamn-oci`, so each layer is validated against its
//! digest. No prefix is resolved and no database is read.

use std::{fmt, fmt::Write as _, path::PathBuf, str::FromStr};

use anyhow::{Context as _, ensure};
use clap::Args;
use serde_json::Value;
use wamn_digest::Digest;
use wamn_oci::package_artifact::PACKAGE_MANIFEST_MEDIA_TYPE;
use wamn_oci::package_artifact::{ArtifactReference, PackageRegistry, Repository};
use wamn_oci_reference::OciTag;

use crate::package_verbs::package_registry;

/// Arguments of `wamn inspect`.
#[derive(Debug, Args)]
pub struct InspectArgs {
    /// Full digest `sha256:<hex>` or tag `<package_id>-<version>` of an artifact from `wamn publish`.
    reference: PackageReference,
}

/// Arguments of `wamn diff`.
#[derive(Debug, Args)]
pub struct DiffArgs {
    /// Full digest or tag of the first package artifact.
    from: PackageReference,
    /// Full digest or tag of the second package artifact.
    to: PackageReference,
}

#[derive(Clone, Debug)]
enum PackageReference {
    Digest(Digest),
    Tag(OciTag),
}

impl FromStr for PackageReference {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.starts_with("sha256:") {
            Ok(Self::Digest(value.parse()?))
        } else {
            Ok(Self::Tag(value.parse()?))
        }
    }
}

impl fmt::Display for PackageReference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Digest(digest) => digest.fmt(formatter),
            Self::Tag(tag) => tag.fmt(formatter),
        }
    }
}

/// Print layer 0 of the package artifact, its exact bytes.
///
/// # Errors
///
/// When the artifact does not exist or cannot be pulled.
pub async fn inspect(args: InspectArgs, registry_auth_file: Option<PathBuf>) -> anyhow::Result<()> {
    let (registry, _) = package_registry(registry_auth_file)?;
    let manifest = layer_zero(&registry, &args.reference).await?;
    println!(
        "{}",
        String::from_utf8(manifest).context("layer 0 is not UTF-8")?
    );
    Ok(())
}

/// Print every JSON pointer where layer 0 of the two artifacts differs.
///
/// # Errors
///
/// When an artifact does not exist, cannot be pulled, or its layer 0 is not
/// JSON.
pub async fn diff(args: DiffArgs, registry_auth_file: Option<PathBuf>) -> anyhow::Result<()> {
    let (registry, _) = package_registry(registry_auth_file)?;
    let mut documents = Vec::new();
    for package in [&args.from, &args.to] {
        let bytes = layer_zero(&registry, package).await?;
        documents.push(
            serde_json::from_slice::<Value>(&bytes)
                .with_context(|| format!("parse layer 0 of {package}"))?,
        );
    }
    print!("{}", diff_documents(&documents[0], &documents[1]));
    Ok(())
}

/// Layer 0 of the package artifact whose full digest or tag is `package`.
async fn layer_zero(
    registry: &PackageRegistry,
    package: &PackageReference,
) -> anyhow::Result<Vec<u8>> {
    let reference = match package {
        PackageReference::Digest(digest) => ArtifactReference::Digest(*digest),
        PackageReference::Tag(tag) => ArtifactReference::Tag(tag),
    };
    let artifact = Repository::open(registry, reference)?
        .pull()
        .await?
        .with_context(|| format!("package artifact {package} does not exist in the registry"))?;

    let first = artifact
        .layers
        .into_iter()
        .next()
        .with_context(|| format!("package artifact {package} has no layers"))?;
    ensure!(
        first.media_type == PACKAGE_MANIFEST_MEDIA_TYPE,
        "layer 0 of package artifact {package} is {}, not {PACKAGE_MANIFEST_MEDIA_TYPE}",
        first.media_type
    );
    Ok(first.bytes)
}

/// One line per JSON pointer where `from` and `to` differ: `- <pointer> <old>`
/// for a removed value, `+ <pointer> <new>` for an added one, and both for a
/// changed one. Objects and arrays are compared member by member.
fn diff_documents(from: &Value, to: &Value) -> String {
    let mut lines = String::new();
    diff_values("", Some(from), Some(to), &mut lines);
    lines
}

fn diff_values(pointer: &str, from: Option<&Value>, to: Option<&Value>, lines: &mut String) {
    match (from, to) {
        (Some(Value::Object(left)), Some(Value::Object(right))) => {
            let mut keys = left.keys().chain(right.keys()).collect::<Vec<_>>();
            keys.sort();
            keys.dedup();
            for key in keys {
                let escaped = key.replace('~', "~0").replace('/', "~1");
                diff_values(
                    &format!("{pointer}/{escaped}"),
                    left.get(key),
                    right.get(key),
                    lines,
                );
            }
        }
        (Some(Value::Array(left)), Some(Value::Array(right))) => {
            for index in 0..left.len().max(right.len()) {
                diff_values(
                    &format!("{pointer}/{index}"),
                    left.get(index),
                    right.get(index),
                    lines,
                );
            }
        }
        (left, right) if left == right => {}
        (left, right) => {
            if let Some(value) = left {
                let _ = writeln!(lines, "- {pointer} {value}");
            }
            if let Some(value) = right {
                let _ = writeln!(lines, "+ {pointer} {value}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::diff_documents;

    #[test]
    fn the_diff_names_each_changed_pointer() {
        let from =
            json!({"package": {"id": "a", "version": "1.0.0"}, "tables": ["x", "y"], "a/b": 1});
        let to = json!({"package": {"id": "a", "version": "1.1.0"}, "tables": ["x"], "c": true, "a/b": 1});
        let rendered = diff_documents(&from, &to);
        let mut changes = std::collections::BTreeMap::new();
        for line in rendered.lines() {
            let mut fields = line.splitn(3, ' ');
            let action = fields.next().unwrap();
            let pointer = fields.next().unwrap();
            let value: serde_json::Value = serde_json::from_str(fields.next().unwrap()).unwrap();
            assert!(changes.insert((action, pointer), value).is_none());
        }
        for pointer in ["/c", "/package/version", "/tables/1"] {
            assert_eq!(
                changes.remove(&("-", pointer)).as_ref(),
                from.pointer(pointer)
            );
            assert_eq!(
                changes.remove(&("+", pointer)).as_ref(),
                to.pointer(pointer)
            );
        }
        assert!(changes.is_empty());
        assert!(diff_documents(&from, &from).is_empty());
    }
}
