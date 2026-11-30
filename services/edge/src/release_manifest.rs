//! The edge's verified serving manifest loader.
use crate::serving_context::{ReleaseTarget, ServingContext};
use anyhow::Context as _;
use wamn_edge_document::ServingManifest;

/// Verify bytes delivered by an edge release bundle.
pub fn load_canonical_bytes(
    bytes: &[u8],
    origin: &str,
    target: ReleaseTarget,
) -> anyhow::Result<ServingContext> {
    let manifest = ServingManifest::from_canonical_bytes(bytes)
        .with_context(|| format!("read serving manifest {origin}"))?;
    ServingContext::new(manifest, target)
        .with_context(|| format!("admit components from serving manifest {origin}"))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use wamn_component_policy::{
        AdmittedComponent, AdmittedComponentOperation, ComponentDescriptor,
        ComponentPackageCoordinate,
    };
    use wamn_edge_document::{SERVING_MANIFEST_FORMAT_VERSION, ServingComponent, ServingRelease};
    use wamn_package::PackageCoordinate;

    use super as loader;
    use super::*;

    const COMPONENT: &str =
        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn fixture() -> ServingManifest {
        ServingManifest {
            format_version: SERVING_MANIFEST_FORMAT_VERSION,
            release: ServingRelease {
                packages: BTreeSet::from([PackageCoordinate::new(
                    "cat".parse().unwrap(),
                    "1.0.0".parse().unwrap(),
                )
                .unwrap()]),
            },
            components: BTreeSet::from([ServingComponent {
                package_id: "cat".parse().unwrap(),
                descriptor: ComponentDescriptor::new(
                    AdmittedComponent {
                        target: ComponentPackageCoordinate {
                            project_env_key: "org-a--dev--project".parse().unwrap(),
                            package_id: "cat".parse().unwrap(),
                            package_version: "1.0.0".parse().unwrap(),
                        },
                        component: "transform".parse().unwrap(),
                        interface_version: "0.1".parse().unwrap(),
                        operations: BTreeMap::from([(
                            "map".parse().unwrap(),
                            AdmittedComponentOperation {
                                host_transaction: false,
                                input_ports: Vec::new(),
                                output_ports: Vec::new(),
                                parameters: Vec::new(),
                                committed_result_schema: None,
                                registered_operation: None,
                            },
                        )]),
                        component_digest: COMPONENT.parse().unwrap(),
                        imports: Vec::new(),
                        imports_fingerprint: wamn_digest::canonical_json_sha256(
                            &serde_json::json!([]),
                        ),
                        effects: Vec::new(),
                    },
                    Vec::new(),
                ),
            }]),
            routes: BTreeSet::new(),
            attachments: BTreeMap::new(),
            host_routes: BTreeSet::new(),
        }
    }

    #[test]
    fn loading_refuses_an_effect_projection_its_imports_do_not_derive() {
        let mut manifest = fixture();
        let mut component = manifest.components.pop_first().unwrap();
        component.descriptor.imports = vec!["wamn:postgres/client@0.1.0".to_owned()];
        manifest.components.insert(component);
        assert!(
            loader::load_canonical_bytes(
                &manifest.canonical_bytes(),
                "effect projection",
                target()
            )
            .is_err()
        );
    }

    #[test]
    fn loading_admits_an_effect_projection_its_imports_derive() {
        let mut manifest = fixture();
        let mut component = manifest.components.pop_first().unwrap();
        component.descriptor.imports = vec!["wasi:clocks/monotonic-clock@0.2.3".to_owned()];
        manifest.components.insert(component);
        loader::load_canonical_bytes(&manifest.canonical_bytes(), "effect projection", target())
            .unwrap();
    }

    fn target() -> ReleaseTarget {
        ReleaseTarget::new("t1--dev--project".parse().unwrap(), "prod".parse().unwrap())
    }
}
