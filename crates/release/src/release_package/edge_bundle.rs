//! Build a local edge release from a finished package.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use wamn_component_policy::{AMBIENT_CLI_INTERFACES, ComponentAdmission, PackageManifest};
use wamn_digest::{Digest, bytes_sha256, canonical_json_bytes};
use wamn_edge_document::edge_bundle::{
    BUNDLE_FILE_NAME, BUNDLE_FORMAT, EdgeBundle, EdgeGrants, GRANTS_FILE_NAME, local_component_path,
};
use wamn_edge_document::{
    RELEASE_MANIFEST_FILE_NAME, RouteAttachment, SERVING_MANIFEST_FORMAT_VERSION, ServingComponent,
    ServingManifest, ServingRelation, ServingRelease, ServingRoute,
};
use wamn_package::ComponentConnectionType;
use wamn_package::manifest::OperationVisibility;
use wamn_role::RoleName;

use super::{VerifiedPackage, verify_package};
use crate::publish_release::{resolve_owned_route_methods, route_contracts};

/// Admit the finished package and install a new bundle. Return the digest for release.digest.
pub fn write(
    engine: &dyn ComponentAdmission,
    package: &Path,
    grants: &Path,
    output: &Path,
) -> Result<Digest> {
    ensure!(
        !output.try_exists()?,
        "output already exists: {}",
        output.display()
    );
    let verified = verify_package(engine, package)
        .with_context(|| format!("verify package {}", package.display()))?;
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let staging = tempfile::tempdir_in(parent)?;
    let digest = write_files(verified, grants, staging.path())?;
    renameat_with(CWD, staging.path(), CWD, output, RenameFlags::NOREPLACE)
        .with_context(|| format!("install edge bundle at {}", output.display()))?;
    Ok(digest)
}

fn write_files(verified: VerifiedPackage, grants: &Path, directory: &Path) -> Result<Digest> {
    let VerifiedPackage {
        coordinate,
        mut manifest,
        components,
        migrations,
    } = verified;
    let id = &manifest.package.id;
    ensure!(
        !manifest
            .custom_operations
            .values()
            .any(|operation| operation.type_ == wamn_package::OperationType::EventHandler),
        "package {id} declares event handlers, which the edge does not support"
    );
    let names = || {
        manifest
            .components
            .keys()
            .map(wamn_package::manifest::source_name::SourceName::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let deploy = manifest
        .deploy
        .take()
        .context("missing compiled deployment")?;
    ensure!(
        manifest.base_dependencies.is_empty() && deploy.base_packages.is_empty(),
        "package {id} components [{}] require base packages",
        names()
    );
    ensure!(
        manifest.models.is_empty() && migrations.is_empty(),
        "package {id} components [{}] require SQL models or migrations",
        names()
    );
    for (name, component) in &manifest.components {
        ensure!(
            !component.edge_connections,
            "package {id} component {name} declares edge_connections, but the edge cannot call other devices"
        );
    }
    let grants = permissions(&manifest, grants)?;

    let id = id.clone();
    let contracts = route_contracts(&BTreeMap::from([(id.clone(), manifest)]));
    let attachments = resolve_owned_route_methods(deploy.routes, &contracts)?
        .into_iter()
        .map(|(name, route)| {
            (
                name,
                RouteAttachment {
                    package_id: route.package_id,
                    component: route.component,
                    operation: route.operation,
                    definition: route.definition,
                    auth_policy: route.auth_policy,
                    registered_operation: route.registered_operation,
                },
            )
        })
        .collect();
    let mut serving = ServingManifest {
        format_version: SERVING_MANIFEST_FORMAT_VERSION,
        release: ServingRelease {
            packages: [coordinate].into(),
        },
        components: BTreeSet::new(),
        routes: BTreeSet::new(),
        attachments,
        host_routes: [wamn_routes::HostRouteSet::App].into(),
    };
    for component in components {
        let descriptor = component.descriptor();
        for import in &descriptor.imports {
            ensure!(
                provided(import),
                "package {id} component {} needs {import}, which the edge does not provide",
                descriptor.component
            );
        }
        for requirement in &descriptor.connections {
            wamn_edge_document::edge_bundle::connection_binding(&id, requirement, None).map_err(
                |cause| anyhow::anyhow!("package {id} component {}: {cause}", descriptor.component),
            )?;
        }
        for operation in descriptor.operations.keys() {
            let contract = contracts
                .get(&(id.clone(), operation.clone()))
                .with_context(|| {
                    format!(
                        "package {id} component {} has no contract for {operation}",
                        descriptor.component
                    )
                })?;
            serving.routes.insert(ServingRoute {
                package_id: id.clone(),
                component: descriptor.component.clone(),
                operation: operation.clone(),
                type_: contract.type_,
                reads: contract
                    .reads()
                    .iter()
                    .map(|(schema, relation)| ServingRelation {
                        schema: schema.clone(),
                        relation: relation.clone(),
                    })
                    .collect(),
                revision: contract.revision().map(str::to_owned),
                idempotency: contract.idempotency.clone(),
            });
        }
        fs::write(
            local_component_path(directory, &descriptor.component_digest),
            component.bytes(),
        )?;
        serving.components.insert(ServingComponent {
            package_id: id.clone(),
            descriptor: component.into_descriptor(),
        });
    }
    write_documents(directory, &serving, &grants)
}

// Admission checked the package and version. The edge binds only these interfaces.
fn provided(import: &str) -> bool {
    if matches!(
        ComponentConnectionType::from_import(import),
        Some(ComponentConnectionType::Http | ComponentConnectionType::Device)
    ) {
        return true;
    }
    let Some((interface, _)) = import.rsplit_once('@') else {
        return false;
    };
    AMBIENT_CLI_INTERFACES.contains(&interface)
        || matches!(
            interface,
            "wamn:node/types"
                | "wamn:log/logging"
                | "wasi:logging/logging"
                | "wasi:io/error"
                | "wasi:io/poll"
                | "wasi:io/streams"
                | "wasi:clocks/monotonic-clock"
                | "wasi:clocks/wall-clock"
                | "wasi:random/random"
                | "wasi:random/insecure"
                | "wasi:random/insecure-seed"
        )
}

fn write_documents(
    directory: &Path,
    serving: &ServingManifest,
    grants: &EdgeGrants,
) -> Result<Digest> {
    let manifest = serving.canonical_bytes();
    ServingManifest::from_canonical_bytes(&manifest)?;
    fs::write(directory.join(RELEASE_MANIFEST_FILE_NAME), &manifest)?;
    let grants = canonical_json_bytes(&serde_json::to_value(grants)?);
    fs::write(directory.join(GRANTS_FILE_NAME), &grants)?;
    let bundle = canonical_json_bytes(&serde_json::to_value(EdgeBundle {
        format: BUNDLE_FORMAT,
        manifest: bytes_sha256(&manifest),
        grants: bytes_sha256(&grants),
    })?);
    fs::write(directory.join(BUNDLE_FILE_NAME), &bundle)?;
    Ok(bytes_sha256(&bundle))
}

fn permissions(manifest: &PackageManifest, path: &Path) -> Result<EdgeGrants> {
    let input: BTreeMap<String, Vec<String>> = serde_saphyr::from_slice(&fs::read(path)?)
        .with_context(|| format!("read grants {}", path.display()))?;
    let mut grants = EdgeGrants::default();
    for (role, operations) in input {
        ensure!(
            role.parse::<RoleName>()
                .is_ok_and(|parsed| parsed.as_str() == role),
            "{}: package {} has invalid edge role {role:?}",
            path.display(),
            manifest.package.id
        );
        let mut permissions = BTreeSet::new();
        for name in operations {
            let description = manifest
                .compiled_operations
                .get(name.as_str())
                .filter(|description| {
                    description.operation.visibility == OperationVisibility::Public
                })
                .with_context(|| {
                    format!(
                        "{}: package {} has no public operation {name} for role {role}",
                        path.display(),
                        manifest.package.id
                    )
                })?;
            permissions.insert(description.operation.operation.as_str().to_owned());
        }
        grants.roles.insert(role, permissions);
    }
    Ok(grants)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_edge_does_not_provide_topics() {
        assert!(!super::provided("wamn:topic/publisher@0.1.0"));
    }
}
