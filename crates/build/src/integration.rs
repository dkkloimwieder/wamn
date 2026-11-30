//! Build and publish WebAssembly integration artifacts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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

fn source_files(
    root: &Path,
    directory: &Path,
    files: &mut BTreeMap<String, Digest>,
) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if matches!(entry.file_name().to_str(), Some("target" | ".git")) {
            continue;
        }
        let type_ = entry.file_type()?;
        ensure!(
            !type_.is_symlink(),
            "integration source contains a symbolic link: {}",
            path.display()
        );
        if type_.is_dir() {
            source_files(root, &path, files)?;
        } else if type_.is_file() {
            files.insert(
                path.strip_prefix(root)?.to_string_lossy().into_owned(),
                bytes_sha256(&std::fs::read(path)?),
            );
        }
    }
    Ok(())
}

fn source_digest(root: &Path) -> anyhow::Result<Digest> {
    let mut files = BTreeMap::new();
    source_files(root, root, &mut files)?;
    let output = std::process::Command::new("cargo")
        .args([
            "locate-project",
            "--workspace",
            "--message-format",
            "plain",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .output()
        .context("resolve integration workspace")?;
    ensure!(
        output.status.success(),
        "resolve integration workspace: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let manifest = PathBuf::from(std::str::from_utf8(&output.stdout)?.trim());
    let workspace = manifest
        .parent()
        .context("integration workspace directory")?;
    for name in ["Cargo.toml", "Cargo.lock"] {
        files.insert(
            format!("workspace/{name}"),
            bytes_sha256(&std::fs::read(workspace.join(name))?),
        );
    }
    Ok(bytes_sha256(&canonical_json_bytes(&json!(files))))
}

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
/// Returns an error if the source changes during the build, the build fails,
/// or the component fails admission.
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
    let inputs = source_digest(&root)?;
    let component_path = build_component(&repository, &root.join("Cargo.toml")).await?;
    let component = std::fs::read(component_path)?;
    validate_imports(&component, &code)?;
    ensure!(
        inputs == source_digest(&root)?,
        "integration sources changed during the build"
    );
    let (config, manifest) = encode_artifact(&code, inputs, &component);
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

fn encode_artifact(
    code: &IntegrationCode,
    source_digest: Digest,
    component: &[u8],
) -> (Vec<u8>, Vec<u8>) {
    let config = canonical_json_bytes(&json!({
        "code": code,
        "runtime_type": RuntimeType::Wasm,
        "source_digest": source_digest,
    }));
    let manifest = encode_manifest(&config, component);
    (config, manifest)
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

    async fn compile_fixture(checkout: &Path) -> Vec<u8> {
        let manifest = checkout.join(FIXTURE_PATH).join("Cargo.toml");
        let file = build_component(checkout, &manifest).await.unwrap();
        fs::read(file).unwrap()
    }

    #[tokio::test]
    async fn build_digest_tracks_source_bytes_and_survives_another_checkout() {
        let first = fixture();
        let second = fixture();
        let first_component = compile_fixture(first.path()).await;
        let second_component = compile_fixture(second.path()).await;

        let code = "fixture".parse().unwrap();
        let digest = |checkout: &Path, component: &[u8]| {
            let inputs = source_digest(&checkout.join(FIXTURE_PATH)).unwrap();
            let (_, manifest) = encode_artifact(&code, inputs, component);
            bytes_sha256(&manifest)
        };

        let original = digest(first.path(), &first_component);
        assert_eq!(original, digest(second.path(), &second_component));

        let source = first.path().join(FIXTURE_PATH).join("src/lib.rs");
        let bytes = fs::read_to_string(&source).unwrap();
        fs::write(source, format!("{bytes}\n// A source-only edit.\n")).unwrap();
        assert_ne!(original, digest(first.path(), &first_component));
    }
}
