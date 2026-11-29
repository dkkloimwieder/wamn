//! OCI manifests for integration artifacts.

use oci_client::manifest::OCI_IMAGE_MEDIA_TYPE;
use serde_json::json;

use super::artifact_layer;

/// Encode the canonical manifest for an integration configuration and component.
pub fn encode_manifest(config: &[u8], component: &[u8]) -> Vec<u8> {
    wamn_digest::canonical_json_bytes(&json!({
        "schemaVersion": 2,
        "mediaType": OCI_IMAGE_MEDIA_TYPE,
        "artifactType": "application/vnd.wamn.integration.v1",
        "config": artifact_layer("application/vnd.wamn.integration.config.v1+json", config, None),
        "layers": [artifact_layer("application/wasm", component, None)],
    }))
}
