//! Read package artifacts (docs/operations/building.md#reading-a-pushed-package).
//!
//! A package artifact is the one owner of the component facts of its package,
//! and the OCI registry is the one owner of package facts: no database holds a
//! package row. `push-package` pushes an artifact only after every test
//! passed. This crate pulls an artifact by its full digest or by its tag
//! `<package_id>-<version>`. The OCI client checks the manifest and each layer
//! against their digests. The first layer contains the published package
//! document, including the admitted component facts.
//!
//! `wamn-release` packs and pushes package artifacts with [`Repository`].
//!
//! The crate also owns the registry credential ([`registry_credentials`]) and
//! the OCI trust roots ([`read_ca_bundles`]) that every registry client reads,
//! the host's included. This module does not use the component adapter or
//! `wamn-engine`; the artifact reference rule is in `wamn-oci-reference`.

pub mod integration;
pub mod registry_credentials;
mod registry_pull;
mod registry_source;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use oci_client::errors::{OciDistributionError, OciErrorCode};
use oci_client::manifest::{OCI_IMAGE_MEDIA_TYPE, OciDescriptor, OciImageManifest};
use oci_client::secrets::RegistryAuth;
use oci_client::{Client as OciClient, Reference};
use wamn_digest::{Digest, bytes_sha256};
use wamn_oci_reference::{OciTag, parse_component_artifact_base};

use crate::package_artifact::registry_credentials::{
    RegistryCredentials, read_registry_credentials,
};
use crate::package_artifact::registry_source::RegistrySource;

/// Artifact type of a package artifact.
pub const PACKAGE_ARTIFACT_TYPE: &str = "application/vnd.wamn.package.v3";

/// Standard OCI timestamp used only by development package coordinates.
pub const CREATED_ANNOTATION: &str = "org.opencontainers.image.created";

const DEV_TAG_SUFFIX: &str = "-dev.h";
const DEV_TAG_DIGEST_LENGTH: usize = 12;

/// Append the development suffix to a base package version.
pub fn development_tag(base: &str, digest: &Digest) -> String {
    format!(
        "{base}{DEV_TAG_SUFFIX}{}",
        &digest.hex()[..DEV_TAG_DIGEST_LENGTH]
    )
}

/// Whether a coordinate ends with the development content digest suffix.
pub fn is_dev_tag(tag: &OciTag) -> bool {
    tag.as_str()
        .rsplit_once(DEV_TAG_SUFFIX)
        .is_some_and(|(prefix, hex)| {
            !prefix.is_empty()
                && hex.len() == DEV_TAG_DIGEST_LENGTH
                && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

/// Operator commands read the registry credential file from this variable.
pub const REGISTRY_AUTH_FILE_ENV: &str = "WAMN_REGISTRY_AUTH_FILE";

/// Environment variable for extra registry CA paths in the native commands.
pub const REGISTRY_CA_PATHS_ENV: &str = "WAMN_OCI_CA_PATHS";

/// Split a path list with the platform's path separator and skip empty entries.
pub fn parse_registry_ca_paths(value: Option<&OsStr>) -> Vec<PathBuf> {
    value
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|path| !path.as_os_str().is_empty())
        .collect()
}

/// Media type of the published package document, the first layer.
pub const PACKAGE_MANIFEST_MEDIA_TYPE: &str = "application/vnd.wamn.package.manifest.v3+json";

/// Media type of the migrations tar, the second layer.
pub const PACKAGE_TAR_MEDIA_TYPE: &str = "application/vnd.wamn.package.v1.tar";

/// Empty configuration blob for artifacts without image settings.
pub const EMPTY_CONFIG: &[u8] = b"{}";

/// The read and connect bound of one registry request.
const REGISTRY_IO_TIMEOUT: Duration = Duration::from_secs(30);

/// Read the PEM CA bundles at `paths`, in order, as extra OCI trust roots.
///
/// The OCI clients share the additional trust roots read from these paths.
pub fn read_ca_bundles(paths: &[PathBuf]) -> Result<Vec<Vec<u8>>, ComponentArtifactCaError> {
    paths
        .iter()
        .map(|path| {
            std::fs::read(path).map_err(|source| ComponentArtifactCaError::unreadable(path, source))
        })
        .collect()
}

/// Contextual refusal from the extra OCI trust-root boundary.
#[derive(Debug)]
pub struct ComponentArtifactCaError {
    path: PathBuf,
    source: std::io::Error,
}

impl ComponentArtifactCaError {
    fn unreadable(path: &Path, source: std::io::Error) -> Self {
        Self {
            path: path.to_owned(),
            source,
        }
    }
}

impl fmt::Display for ComponentArtifactCaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "OCI CA bundle {}: oci-ca-bundle-unreadable",
            self.path.display()
        )
    }
}

impl std::error::Error for ComponentArtifactCaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// How a package registry authenticates requests.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(untagged)]
pub enum RegistryAuthSource {
    /// Credentials issued for this operation stay in memory.
    #[serde(skip)]
    Supplied(RegistryCredentials),
    File(PathBuf),
    Anonymous,
}

/// The registry inputs that read and push package artifacts.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct PackageRegistry {
    /// Explicit `<registry>/<repository>` base for package artifacts.
    pub artifact_base: String,
    #[serde(rename = "registry_auth_file")]
    pub auth: RegistryAuthSource,
    /// Use plain HTTP for exactly the registry in `artifact_base`.
    pub insecure_registry: bool,
    /// PEM CA bundles trusted for the registry.
    pub oci_ca_paths: Vec<PathBuf>,
}

impl PackageRegistry {
    /// Resolve credentials for the configured registry.
    pub fn resolve_credentials(&self) -> anyhow::Result<Option<Cow<'_, RegistryCredentials>>> {
        let base = parse_component_artifact_base(&self.artifact_base)?;
        match &self.auth {
            RegistryAuthSource::Supplied(credentials) => Ok(Some(Cow::Borrowed(credentials))),
            RegistryAuthSource::Anonymous => Ok(None),
            RegistryAuthSource::File(path) => read_registry_credentials(path, base.registry())
                .map(|credentials| credentials.map(Cow::Owned))
                .with_context(|| format!("load the credential for registry {}", base.registry())),
        }
    }
}

/// One layer of a package artifact.
#[derive(Debug, Clone)]
pub struct PackedLayer {
    /// The layer media type.
    pub media_type: String,
    /// The layer annotations.
    pub annotations: BTreeMap<String, String>,
    /// The layer bytes.
    pub bytes: Vec<u8>,
}

/// Verified package content and the metadata of its published manifest.
#[derive(Debug)]
pub struct PulledPackage {
    pub digest: wamn_digest::Digest,
    pub layers: Vec<PackedLayer>,
    pub annotations: BTreeMap<String, String>,
}

/// Whether `error` says the artifact does not exist.
fn artifact_is_absent(error: &OciDistributionError) -> bool {
    match error {
        OciDistributionError::RegistryError { envelope, .. } => {
            !envelope.errors.is_empty()
                && envelope.errors.iter().all(|error| {
                    matches!(
                        error.code,
                        OciErrorCode::ManifestUnknown
                            | OciErrorCode::NameUnknown
                            | OciErrorCode::NotFound
                    )
                })
        }
        OciDistributionError::ImageManifestNotFoundError(_)
        | OciDistributionError::ServerError { code: 404, .. } => true,
        _ => false,
    }
}

/// A tag or a parsed immutable artifact identity.
#[derive(Debug, Clone, Copy)]
pub enum ArtifactReference<'a> {
    Tag(&'a OciTag),
    Digest(wamn_digest::Digest),
}

impl<'a> From<&'a OciTag> for ArtifactReference<'a> {
    fn from(tag: &'a OciTag) -> Self {
        Self::Tag(tag)
    }
}

impl From<&wamn_digest::Digest> for ArtifactReference<'_> {
    fn from(digest: &wamn_digest::Digest) -> Self {
        Self::Digest(*digest)
    }
}

/// One open registry repository and the tag or digest of one package.
pub struct Repository {
    client: OciClient,
    auth: RegistryAuth,
    reference: Reference,
}

/// Names the reference only: the credential must not reach a log.
impl std::fmt::Debug for Repository {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Repository")
            .field("reference", &self.reference)
            .finish_non_exhaustive()
    }
}

/// The JSON descriptor for one artifact layer.
pub fn artifact_layer(
    media_type: &str,
    bytes: &[u8],
    annotations: Option<&BTreeMap<String, String>>,
) -> serde_json::Value {
    let mut layer = serde_json::json!({
        "mediaType": media_type,
        "digest": bytes_sha256(bytes),
        "size": bytes.len(),
    });
    if let Some(annotations) = annotations {
        layer["annotations"] = serde_json::json!(annotations);
    }
    layer
}

/// Encode a canonical artifact manifest with an empty image configuration.
pub fn encode_artifact_manifest(
    artifact_type: &str,
    layers: impl IntoIterator<Item = serde_json::Value>,
    annotations: Option<&BTreeMap<String, String>>,
) -> Vec<u8> {
    let mut manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MEDIA_TYPE,
        "artifactType": artifact_type,
        "config": artifact_layer("application/vnd.oci.empty.v1+json", EMPTY_CONFIG, None),
        "layers": layers.into_iter().collect::<Vec<_>>(),
    });
    if let Some(annotations) = annotations {
        manifest["annotations"] = serde_json::json!(annotations);
    }
    wamn_digest::canonical_json_bytes(&manifest)
}

/// Whether the parsed image reference has a tag, including an implied tag.
pub fn image_has_tag(image: &str) -> anyhow::Result<bool> {
    Ok(image.parse::<Reference>()?.tag().is_some())
}

/// The digest text of an image reference, when it has a digest.
pub fn image_digest(image: &str) -> anyhow::Result<Option<String>> {
    Ok(image.parse::<Reference>()?.digest().map(str::to_owned))
}

/// Whether a manifest has exactly one Wasm layer with the requested digest.
pub fn wasm_layer_matches(bytes: &[u8], digest: &wamn_digest::Digest) -> serde_json::Result<bool> {
    Ok(wasm_layer(bytes, digest)?.is_some())
}

fn wasm_layer(bytes: &[u8], digest: &Digest) -> serde_json::Result<Option<OciDescriptor>> {
    let manifest: OciImageManifest = serde_json::from_slice(bytes)?;
    let Ok([layer]): Result<[_; 1], _> = manifest.layers.try_into() else {
        return Ok(None);
    };
    Ok((layer.media_type == "application/wasm"
        && layer.digest.parse::<Digest>().ok() == Some(*digest))
    .then_some(layer))
}

/// A single-layer artifact refused by its manifest or registry.
#[derive(Debug)]
pub enum SingleLayerError {
    ArtifactType,
    Layers,
    Read(anyhow::Error),
}

impl Repository {
    /// The repository reference as it appears in registry diagnostics.
    pub fn reference(&self) -> String {
        self.reference.to_string()
    }

    /// Push one blob under its digest.
    pub async fn push_blob(&self, bytes: Vec<u8>, digest: &str) -> anyhow::Result<()> {
        self.client
            .store_auth_if_needed(self.reference.resolve_registry(), &self.auth)
            .await;
        self.client
            .push_blob(&self.reference, bytes, digest)
            .await?;
        Ok(())
    }

    /// Push the encoded image manifest to the open reference.
    pub async fn push_image_manifest(&self, bytes: Vec<u8>) -> anyhow::Result<()> {
        self.client
            .store_auth_if_needed(self.reference.resolve_registry(), &self.auth)
            .await;
        self.client
            .push_manifest_raw(
                &self.reference,
                bytes,
                http::HeaderValue::from_static(OCI_IMAGE_MEDIA_TYPE),
            )
            .await?;
        Ok(())
    }

    /// Open the repository of `registry` at `reference`: a full digest
    /// `sha256:<hex>` or a tag `<package_id>-<version>`.
    ///
    /// # Errors
    ///
    /// When the reference or the base is not valid, or the credential or the
    /// CA bundles cannot be read.
    pub fn open<'a>(
        registry: &PackageRegistry,
        reference: impl Into<ArtifactReference<'a>>,
    ) -> anyhow::Result<Self> {
        let credentials = registry.resolve_credentials()?.map(Cow::into_owned);
        Self::with_credentials(registry, reference, credentials)
    }

    /// Open a repository with a host-resolved credential, including metadata tokens.
    pub fn with_credentials<'a>(
        registry: &PackageRegistry,
        reference: impl Into<ArtifactReference<'a>>,
        credentials: Option<RegistryCredentials>,
    ) -> anyhow::Result<Self> {
        let auth = credentials.map_or(RegistryAuth::Anonymous, RegistryCredentials::into_auth);
        let base = parse_component_artifact_base(&registry.artifact_base)
            .context("read the package artifact base")?;
        let ca_bundles = read_ca_bundles(&registry.oci_ca_paths)
            .with_context(|| format!("read CA bundles for registry {}", base.registry()))?;
        let reference = match reference.into() {
            ArtifactReference::Digest(digest) => Reference::with_digest(
                base.registry().to_owned(),
                base.repository().to_owned(),
                digest.to_string(),
            ),
            ArtifactReference::Tag(tag) => Reference::with_tag(
                base.registry().to_owned(),
                base.repository().to_owned(),
                tag.to_string(),
            ),
        };
        let source = RegistrySource::new(base, registry.insecure_registry, REGISTRY_IO_TIMEOUT)
            .with_ca_bundles(ca_bundles);
        let client = source.client().context("build the registry client")?;
        Ok(Self {
            client,
            auth,
            reference,
        })
    }

    /// Read the Wasm bytes pinned by both the image reference and the package.
    pub async fn pull_wasm(&self, digest: &Digest) -> anyhow::Result<Vec<u8>> {
        let deadline = tokio::time::Instant::now() + REGISTRY_IO_TIMEOUT;
        let (bytes, _) = self
            .manifest_before(deadline)
            .await?
            .with_context(|| format!("component image {} is missing", self.reference))?;
        let layer = wasm_layer(&bytes, digest)?.with_context(|| {
            format!(
                "component image {} differs from its byte pin",
                self.reference
            )
        })?;
        Ok(registry_pull::blob(&self.client, &self.reference, &layer, deadline).await?)
    }

    /// Pull the sole layer of an artifact with the requested media types.
    pub async fn pull_single_layer(
        &self,
        bytes: &[u8],
        artifact_type: &str,
        media_type: &str,
    ) -> Result<(Vec<u8>, String), SingleLayerError> {
        let manifest: OciImageManifest = serde_json::from_slice(bytes)
            .map_err(|source| SingleLayerError::Read(source.into()))?;
        if manifest.artifact_type.as_deref() != Some(artifact_type) {
            return Err(SingleLayerError::ArtifactType);
        }
        let [layer]: [OciDescriptor; 1] = manifest
            .layers
            .try_into()
            .map_err(|_| SingleLayerError::Layers)?;
        if layer.media_type != media_type {
            return Err(SingleLayerError::Layers);
        }
        let bytes = registry_pull::blob(
            &self.client,
            &self.reference,
            &layer,
            tokio::time::Instant::now() + REGISTRY_IO_TIMEOUT,
        )
        .await
        .map_err(|source| SingleLayerError::Read(source.into()))?;
        Ok((bytes, layer.digest))
    }

    /// The manifest bytes and digest of the reference, or `None` when it does
    /// not exist. This is the read `push-package` makes of a tag before it
    /// pushes it.
    ///
    /// # Errors
    ///
    /// When the registry cannot be read, or the bytes do not hash to the
    /// digest it reports or to the digest the reference names.
    pub async fn manifest(&self) -> anyhow::Result<Option<(Vec<u8>, wamn_digest::Digest)>> {
        self.manifest_before(tokio::time::Instant::now() + REGISTRY_IO_TIMEOUT)
            .await
    }

    async fn manifest_before(
        &self,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<Option<(Vec<u8>, wamn_digest::Digest)>> {
        match registry_pull::retry(
            &self.reference,
            deadline,
            || async {
                self.client
                    .pull_manifest_raw(&self.reference, &self.auth, &[OCI_IMAGE_MEDIA_TYPE])
                    .await
            },
            |error| error,
        )
        .await
        {
            Ok((bytes, digest)) => {
                let digest: wamn_digest::Digest = digest.parse()?;
                Ok(Some((bytes.to_vec(), digest)))
            }
            Err(error) if artifact_is_absent(&error) => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("read package artifact {}", self.reference))
            }
        }
    }

    /// The manifest digest, layers and annotations of the package artifact under the
    /// reference, or `None` when it does not exist. Each layer is validated
    /// against its digest.
    ///
    /// # Errors
    ///
    /// When the reference holds no package artifact, or a layer cannot be
    /// pulled or does not hash to its digest.
    pub async fn pull(&self) -> anyhow::Result<Option<PulledPackage>> {
        let deadline = tokio::time::Instant::now() + REGISTRY_IO_TIMEOUT;
        let Some((bytes, digest)) = self.manifest_before(deadline).await? else {
            return Ok(None);
        };
        let manifest = self.parse_package_image_manifest(&bytes)?;
        let mut layers = Vec::new();
        for layer in &manifest.layers {
            layers.push(self.pull_layer(layer, deadline).await?);
        }
        Ok(Some(PulledPackage {
            digest,
            layers,
            annotations: manifest.annotations.unwrap_or_default(),
        }))
    }

    /// Read the current tag's migration tar only when it differs from the candidate.
    /// The caller already fetched and verified the current tag's image manifest.
    pub async fn predecessor_migrations(
        &self,
        bytes: &[u8],
        candidate: &wamn_digest::Digest,
    ) -> anyhow::Result<(Option<PackedLayer>, Option<String>)> {
        let manifest = self.parse_package_image_manifest(bytes).with_context(|| {
            format!(
                "cannot replace package tag {}; publish under a new tag",
                self.reference
            )
        })?;
        let layer = &manifest.layers[1];
        let migrations = if layer.digest.parse::<wamn_digest::Digest>()? == *candidate {
            None
        } else {
            Some(
                self.pull_layer(layer, tokio::time::Instant::now() + REGISTRY_IO_TIMEOUT)
                    .await?,
            )
        };
        Ok((
            migrations,
            manifest
                .annotations
                .and_then(|mut annotations| annotations.remove(CREATED_ANNOTATION)),
        ))
    }

    fn parse_package_image_manifest(&self, bytes: &[u8]) -> anyhow::Result<OciImageManifest> {
        let manifest: OciImageManifest = serde_json::from_slice(bytes).with_context(|| {
            format!("parse the manifest of package artifact {}", self.reference)
        })?;
        ensure!(
            manifest.artifact_type.as_deref() == Some(PACKAGE_ARTIFACT_TYPE),
            "{} is not a {PACKAGE_ARTIFACT_TYPE} package artifact",
            self.reference
        );
        ensure!(
            matches!(manifest.layers.as_slice(), [package, migrations]
                if package.media_type == PACKAGE_MANIFEST_MEDIA_TYPE
                    && migrations.media_type == PACKAGE_TAR_MEDIA_TYPE),
            "{} must contain wamn.json and a migrations tar, in that order",
            self.reference
        );
        Ok(manifest)
    }

    async fn pull_layer(
        &self,
        layer: &OciDescriptor,
        deadline: tokio::time::Instant,
    ) -> anyhow::Result<PackedLayer> {
        let bytes = registry_pull::blob(&self.client, &self.reference, layer, deadline)
            .await
            .with_context(|| format!("pull a layer of package artifact {}", self.reference))?;
        layer.digest.parse::<wamn_digest::Digest>()?;
        Ok(PackedLayer {
            media_type: layer.media_type.clone(),
            annotations: layer
                .annotations
                .clone()
                .unwrap_or_default()
                .into_iter()
                .collect(),
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_tags_require_a_content_digest() {
        let digest = bytes_sha256(b"source");
        let tag = development_tag("1.0.0", &digest);
        assert_eq!(tag, format!("1.0.0-dev.h{}", &digest.hex()[..12]));
        assert!(is_dev_tag(&tag.parse().unwrap()));

        for tag in ["1.0.0", "1.0.0-dev.h123", "1.0.0-dev.h123456789abz"] {
            assert!(!is_dev_tag(&tag.parse().unwrap()), "{tag}");
        }
    }
}
