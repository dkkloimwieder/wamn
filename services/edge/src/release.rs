//! An edge release loaded from a local bundle directory.
//!
//! The bundle directory holds these files.
//!
//! - `edge-release.json`: the bundle, which names the SHA-256 of the next
//!   three files.
//! - The canonical serving manifest, which carries the component facts.
//! - `grants.json`: the permissions of each role ([`Grants`]).
//! - `ingress.wasm`: a copy of the pinned ingress guest. The edge starts it
//!   separately from the application.
//! - `<sha256>.wasm`: the bytes of each component.
//!
//! The edge configuration pins the digest of `edge-release.json`.
//! The bundle and manifest pin the other files.

use crate::artifact_source::LocalComponentSource;
use crate::release_manifest::load_canonical_bytes;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use crate::native_operation::native_workload::NativeComponent;
use crate::serving_context::{ReleaseTarget, ServingContext};
use anyhow::Context as _;
use bytes::Bytes;
use wamn_component_policy::AdmittedComponent;
use wamn_digest::bytes_sha256;
use wamn_edge_document::RELEASE_MANIFEST_FILE_NAME;
use wamn_edge_document::edge_bundle::{
    BUNDLE_FILE_NAME, BUNDLE_FORMAT, EdgeBundle, GRANTS_FILE_NAME, INGRESS_FILE_NAME,
};
use wamn_package::AttachmentAuthPolicy;
use wamn_package::canonical_name::CanonicalName;

use crate::grants::Grants;

/// A release, its component facts, its grants and its ingress guest, each
/// validated against the pinned bundle digest.
pub struct EdgeRelease {
    bundle_digest: wamn_digest::Digest,
    release: Arc<ServingContext>,
    /// The verified bytes of each component, in the order of `components`.
    bodies: Vec<Bytes>,
    grants: Grants,
    ingress: Bytes,
    http_routes: Vec<wamn_routes::http_route_data::RouteDefinition>,
}

/// Hand-written so a debug print names the guest by size, not by its bytes.
impl fmt::Debug for EdgeRelease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EdgeRelease")
            .field("bundle_digest", &self.bundle_digest)
            .field("release", &self.release)
            .field(
                "body_bytes",
                &self.bodies.iter().map(Bytes::len).sum::<usize>(),
            )
            .field("grants", &self.grants)
            .field("ingress_bytes", &self.ingress.len())
            .field("http_route_count", &self.http_routes.len())
            .finish()
    }
}

impl EdgeRelease {
    /// Load the local bundle whose `edge-release.json` matches `bundle_digest`.
    /// Read each component once and use the project's environment from `target`.
    pub async fn load(
        directory: &Path,
        bundle_digest: &wamn_digest::Digest,
        target: ReleaseTarget,
    ) -> anyhow::Result<Self> {
        let bundle_bytes = read_pinned(directory, BUNDLE_FILE_NAME, bundle_digest)?;
        let bundle: EdgeBundle = serde_json::from_slice(&bundle_bytes)
            .with_context(|| format!("parse {BUNDLE_FILE_NAME}"))?;
        anyhow::ensure!(
            bundle.format == BUNDLE_FORMAT,
            "{BUNDLE_FILE_NAME} has format {}, and this edge reads {BUNDLE_FORMAT}",
            bundle.format
        );

        let manifest_bytes = read_pinned(directory, RELEASE_MANIFEST_FILE_NAME, &bundle.manifest)?;
        let release = load_canonical_bytes(&manifest_bytes, RELEASE_MANIFEST_FILE_NAME, target)?;

        let mut write_providers = std::collections::HashMap::new();
        for route in release
            .manifest()
            .routes
            .iter()
            .filter(|route| !route.type_.is_read())
        {
            let operation = wamn_package::sealed_operation_reference(route.operation.as_str());
            let provider = (&route.package_id, &route.component);
            let first = write_providers.entry(operation).or_insert(provider);
            anyhow::ensure!(
                *first == provider,
                "write operation {operation} has multiple providers: {}::{} and {}::{}",
                first.0,
                first.1,
                provider.0,
                provider.1
            );
        }

        let source = LocalComponentSource::new(directory.to_path_buf());
        let mut bodies = Vec::with_capacity(release.components().len());
        for component in release.components().iter() {
            let bytes = source.pull_verified(&component.component_digest).await?;
            bodies.push(bytes.into());
        }

        let grants_bytes = read_pinned(directory, GRANTS_FILE_NAME, &bundle.grants)?;
        let grants = Grants::parse(&grants_bytes, release.manifest())?;
        let ingress = read_pinned(directory, INGRESS_FILE_NAME, &bundle.ingress)?.into();

        let http_routes = wamn_edge_document::http_routes::route_data(
            &release.admitted_manifest,
            wamn_app::MAX_HOST_CALL_MS,
        )
        .context("project ingress routes")?;

        Ok(Self {
            bundle_digest: bundle_digest.to_owned(),
            release: Arc::new(release),
            bodies,
            grants,
            ingress,
            http_routes,
        })
    }

    /// The pinned digest of `edge-release.json`.
    pub fn bundle_digest(&self) -> &wamn_digest::Digest {
        &self.bundle_digest
    }

    /// The loaded serving manifest and its identity.
    pub fn release(&self) -> &Arc<ServingContext> {
        &self.release
    }

    /// The admitted component facts, one per manifest component.
    pub fn components(&self) -> &Arc<[AdmittedComponent]> {
        self.release.components()
    }

    /// Borrow each admitted fact and its verified bytes to size the engine.
    pub(crate) fn component_bodies(&self) -> impl Iterator<Item = (&AdmittedComponent, &Bytes)> {
        self.components().iter().zip(&self.bodies)
    }

    /// Move the verified bytes to the native loader.
    pub(crate) fn take_native_components(&mut self) -> Vec<NativeComponent> {
        let bodies = std::mem::take(&mut self.bodies);
        self.components()
            .iter()
            .zip(bodies)
            .map(|(fact, bytes)| NativeComponent {
                fact: fact.clone(),
                bytes,
            })
            .collect()
    }

    /// The permissions of each role.
    pub fn grants(&self) -> &Grants {
        &self.grants
    }

    pub(crate) fn http_routes(&self) -> &[wamn_routes::http_route_data::RouteDefinition] {
        &self.http_routes
    }

    pub(crate) fn auth_policy(&self, id: &CanonicalName) -> Option<&AttachmentAuthPolicy> {
        self.release.admitted_manifest.auth_policy(id)
    }

    /// The bytes of the pinned ingress guest.
    pub fn ingress(&self) -> &[u8] {
        &self.ingress
    }

    /// Move the pinned ingress bytes to their workload.
    pub(crate) fn take_ingress(&mut self) -> Bytes {
        std::mem::take(&mut self.ingress)
    }
}

/// Read `name` under `directory` and refuse bytes whose SHA-256 is not `pinned`.
fn read_pinned(
    directory: &Path,
    name: &str,
    pinned: &wamn_digest::Digest,
) -> anyhow::Result<Vec<u8>> {
    let path = directory.join(name);
    let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let digest = bytes_sha256(&bytes);
    anyhow::ensure!(
        digest == *pinned,
        "{name} has digest {digest}, and the release pins {pinned}"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests;
