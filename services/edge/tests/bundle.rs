//! The committed device guest and declarations match the prepared application build.

use std::path::Path;

use wamn_component_policy::{PackageManifest, instance_type, normalize_component_fact};
use wamn_digest::bytes_sha256;
use wamn_edge_document::edge_bundle::local_component_path;
use wamn_edge_document::{RELEASE_MANIFEST_FILE_NAME, RouteAttachment, ServingManifest};
use wamn_package::{AttachmentAuthPolicy, ComponentDeclaration, PackageCoordinate};
use wash_runtime::wasmtime::component::Component;

fn read_prepared(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|error| {
        panic!(
            "read {} ({error}). Run `cargo xtask prepare-tests` first.",
            path.display()
        );
    })
}

#[test]
fn the_committed_device_guest_matches_the_prepared_build() {
    let edge = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture = edge.join("tests/fixtures/edge-device");
    let prepared = edge.join("../../packages/target/wamn/edge_device");
    let manifest =
        std::fs::read(fixture.join(RELEASE_MANIFEST_FILE_NAME)).expect("read the fixture manifest");
    let admitted =
        ServingManifest::from_canonical_bytes(&manifest).expect("admit the fixture manifest");
    let manifest = admitted.manifest();
    let package = PackageManifest::from_slice(&read_prepared(&prepared.join("wamn.json")))
        .expect("read the prepared package declaration");
    let deploy = package
        .deploy
        .expect("the prepared package declares deployment");
    let target = PackageCoordinate::new(package.package.id, package.package.version);
    assert!(
        manifest.release.packages.iter().eq([&target]),
        "the fixture package differs from the prepared package {target:?}"
    );

    assert_eq!(manifest.components.len(), deploy.declarations.len());
    let engine = wamn_engine::build_engine(&[]).expect("build the edge engine");
    for (component, declaration) in deploy.declarations {
        let descriptor = &manifest
            .components
            .iter()
            .find(|served| served.descriptor.component == component)
            .unwrap_or_else(|| panic!("the fixture lacks component {component}"))
            .descriptor;
        let committed = std::fs::read(local_component_path(&fixture, &descriptor.component_digest))
            .expect("read the committed device guest");
        let guest = read_prepared(
            &prepared
                .join("components")
                .join(format!("{component}.wasm")),
        );
        let digest = bytes_sha256(&guest);
        assert_eq!(
            descriptor.component_digest, digest,
            "the fixture digest differs for {component}"
        );
        assert_eq!(
            bytes_sha256(&committed),
            digest,
            "the committed guest {component} differs from the prepared build"
        );
        let guest = Component::new(engine.inner(), &guest).expect("load the prepared guest");
        let guest_type = guest.component_type();
        let imports = guest_type
            .imports(guest.engine())
            .map(|(name, item)| instance_type(name, item.implements).to_owned());
        // Normalization checks the stored effects against the prepared guest's imports.
        let expected = normalize_component_fact(
            ComponentDeclaration {
                target: target.clone(),
                component,
                interface_version: declaration.interface_version,
                operations: declaration.operations,
                connections: declaration.connections,
            },
            digest,
            imports,
            descriptor.effects.clone(),
        )
        .expect("normalize the prepared component declaration");
        assert_eq!(descriptor.imports, expected.imports);
        assert_eq!(descriptor.interface_version, expected.interface_version);
        assert_eq!(descriptor.connections, expected.connections);
        assert_eq!(descriptor.operations, expected.operations);
    }

    for id in manifest
        .attachments
        .keys()
        .filter(|id| !deploy.routes.contains_key(*id))
    {
        assert_eq!(
            admitted.auth_policy(id),
            Some(&AttachmentAuthPolicy::None),
            "extra attachment {id}"
        );
    }
    for (id, mut attachment) in deploy.routes {
        let anonymous = manifest.attachments.iter().any(|(name, route)| {
            route.operation == attachment.operation
                && admitted.auth_policy(name) == Some(&AttachmentAuthPolicy::None)
        });
        assert!(anonymous, "no anonymous attachment for {id}");
        let type_ = package
            .compiled_operations
            .values()
            .map(|description| &description.operation)
            .find(|contract| contract.operation.as_str() == attachment.operation.as_str())
            .unwrap_or_else(|| panic!("the prepared package lacks the operation for {id}"))
            .type_;
        let route = manifest
            .route(
                &attachment.package_id,
                &attachment.component,
                &attachment.operation,
            )
            .unwrap_or_else(|| panic!("the fixture lacks the route for {id}"));
        assert_eq!(
            route.type_, type_,
            "the fixture route type differs for {id}"
        );
        attachment.definition["route"]["method"] = type_.http_method().into();
        let expected = RouteAttachment {
            package_id: attachment.package_id,
            component: attachment.component,
            operation: attachment.operation,
            definition: attachment.definition,
            auth_policy: attachment.auth_policy,
            registered_operation: attachment.registered_operation,
        };
        assert_eq!(
            manifest.attachment(&id),
            Some(&expected),
            "the fixture attachment differs for {id}"
        );
    }
}
