//! Build and publish WebAssembly integration artifacts.

use std::path::Path;

use anyhow::{Context as _, ensure};
use serde_json::json;
use wamn_component_policy::{ComponentImports, PolicyProfile, analyze, instance_type};
use wamn_connection_type::RuntimeType;
use wamn_digest::{Digest, bytes_sha256, canonical_json_bytes};
use wamn_oci::package_artifact::{
    PackageRegistry, Repository, integration::encode_manifest,
    registry_credentials::RegistryCredentials,
};
use wamn_oci_reference::OciTag;
use wamn_registry::integration_code::IntegrationCode;
use wasmparser::{Parser, Payload, Validator};

use crate::build_component;

/// A built integration ready for publication by its manifest digest.
#[derive(Debug)]
pub struct BuiltIntegration {
    code: IntegrationCode,
    config: Vec<u8>,
    component: Vec<u8>,
    manifest: Vec<u8>,
    digest: Digest,
}

impl BuiltIntegration {
    /// The digest of the exact manifest that publication sends.
    pub fn digest(&self) -> Digest {
        self.digest
    }

    /// Publish the integration under a tag derived from its manifest digest.
    ///
    /// # Errors
    ///
    /// Returns an error if the repository cannot open or the registry refuses the push.
    pub async fn push(
        self,
        registry: &PackageRegistry,
        credentials: Option<RegistryCredentials>,
    ) -> anyhow::Result<()> {
        let tag = OciTag::try_from(self.digest.hex())?;
        let destination = Repository::with_credentials(registry, &tag, credentials)?;
        let code = self.code;
        for bytes in [self.config, self.component] {
            let blob_digest = bytes_sha256(&bytes).to_string();
            destination
                .push_blob(bytes, &blob_digest)
                .await
                .with_context(|| {
                    format!(
                        "push integration {code} blob to {}",
                        destination.reference()
                    )
                })?;
        }
        destination
            .push_image_manifest(self.manifest)
            .await
            .with_context(|| {
                format!(
                    "push integration {code} manifest to {}",
                    destination.reference()
                )
            })?;
        Ok(())
    }
}

/// Build and admit an integration before any registry access.
///
/// # Errors
///
/// Returns an error if the build fails or the component fails admission.
pub async fn build(repository: &Path, code: IntegrationCode) -> anyhow::Result<BuiltIntegration> {
    let repository = repository.canonicalize()?;
    let guest = repository.join("apps/guests").join(code.as_str());
    let source = if guest.join("Cargo.toml").is_file() {
        guest
    } else {
        repository.join("integrations").join(code.as_str())
    };
    let root = source
        .canonicalize()
        .with_context(|| format!("find integration {code}"))?;
    let component_path = build_component(&repository, &root.join("Cargo.toml")).await?;
    let component = std::fs::read(component_path)?;
    validate_imports(&component, &code)?;
    let config = canonical_json_bytes(&json!({
        "code": code,
        "runtime_type": RuntimeType::Wasm,
    }));
    let manifest = encode_manifest(&config, &component);
    let digest = bytes_sha256(&manifest);
    Ok(BuiltIntegration {
        code,
        config,
        component,
        manifest,
        digest,
    })
}

fn validate_imports(bytes: &[u8], code: &IntegrationCode) -> anyhow::Result<()> {
    ensure!(
        Parser::is_component(bytes),
        "integration output is not a WebAssembly component"
    );
    Validator::new()
        .validate_all(bytes)
        .context("invalid integration component")?;
    let mut names = Vec::new();
    let mut depth = 0_usize;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::ComponentImportSection(imports) if depth == 0 => {
                for import in imports {
                    let name = import?.name;
                    names.push(instance_type(name.name, name.implements).to_owned());
                }
            }
            Payload::ModuleSection { .. } | Payload::ComponentSection { .. } => depth += 1,
            Payload::End(_) if depth != 0 => depth -= 1,
            _ => {}
        }
    }
    analyze(
        &ComponentImports::new(names),
        PolicyProfile::Integration,
        code.as_str(),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const FIXTURE_PATH: &str = "integrations/fixture";

    fn fixture() -> tempfile::TempDir {
        let checkout = tempfile::tempdir().unwrap();
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let source = crate_dir.join("tests/fixtures/integration");
        let destination = checkout.path().join(FIXTURE_PATH);
        fs::create_dir_all(destination.join("src")).unwrap();
        for file in ["Cargo.toml", "Cargo.lock", "src/lib.rs"] {
            fs::copy(source.join(file), destination.join(file)).unwrap();
        }
        fs::copy(
            crate_dir.join("../../rust-toolchain.toml"),
            checkout.path().join("rust-toolchain.toml"),
        )
        .unwrap();
        checkout
    }

    #[tokio::test]
    async fn build_produces_the_same_artifact_in_two_checkouts() {
        let first = fixture();
        let second = fixture();
        let first = build(first.path(), "fixture".parse().unwrap())
            .await
            .unwrap();
        let second = build(second.path(), "fixture".parse().unwrap())
            .await
            .unwrap();

        assert_eq!(first.digest(), second.digest());
        let config: serde_json::Value = serde_json::from_slice(&first.config).unwrap();
        assert_eq!(config, json!({ "code": "fixture", "runtime_type": "wasm" }));
    }
}
