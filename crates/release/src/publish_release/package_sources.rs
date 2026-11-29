//! Package manifest bytes and generated operation contracts.

use wamn_package::record_history::{HISTORY_TABLE_SUFFIX, is_history_table_name};

use super::{
    BTreeMap, BTreeSet, OperationType, PublishManifestError, PublishManifestErrorType,
    RouteContract, RouteContracts, ServingRelation,
};

/// Collect the compiled operation contracts for the packages in one deployment.
pub fn route_contracts(
    manifests: &BTreeMap<wamn_package::PackageName, wamn_component_policy::PackageManifest>,
) -> Result<RouteContracts, PublishManifestError> {
    let mut types = RouteContracts::new();
    for (package_id, manifest) in manifests {
        for contract in operation_contracts(manifest)? {
            types.insert(
                (package_id.clone(), contract.operation.into()),
                contract.route,
            );
        }
    }
    Ok(types)
}

/// One generated contract of a package.
struct PackageContract {
    operation: wamn_package::registered_operation::RegisteredOperation,
    route: RouteContract,
}

/// Borrow the operation descriptions compiled into a package document.
fn operation_contracts(
    manifest: &wamn_component_policy::PackageManifest,
) -> Result<Vec<PackageContract>, PublishManifestError> {
    #[derive(serde::Deserialize)]
    struct Relation<'a> {
        schema: &'a str,
        table: &'a str,
    }
    let read = || -> anyhow::Result<Vec<PackageContract>> {
        manifest
            .compiled_operations
            .values()
            .map(|description| {
                let contract = &description.operation;
                let reads = if contract.type_.is_read() {
                    contract
                        .relations
                        .iter()
                        .map(|relation| {
                            let relation: Relation<'_> = serde::Deserialize::deserialize(relation)?;
                            let table = if is_history_table_name(relation.table) {
                                &relation.table[..relation.table.len() - HISTORY_TABLE_SUFFIX.len()]
                            } else {
                                relation.table
                            };
                            Ok(ServingRelation {
                                schema: relation.schema.to_owned(),
                                relation: table.to_owned(),
                            })
                        })
                        .collect::<anyhow::Result<BTreeSet<_>>>()?
                } else {
                    BTreeSet::new()
                };
                let revision = contract
                    .record
                    .as_ref()
                    .and_then(|record| record["revision_field"].as_str())
                    .filter(|_| contract.type_ == OperationType::Get)
                    .map(str::to_owned);
                let idempotency = (!contract.type_.is_read())
                    .then(|| wamn_package::client_plan::idempotency_field(&description.input))
                    .flatten();
                Ok(PackageContract {
                    operation: contract.operation.clone(),
                    route: RouteContract {
                        type_: contract.type_,
                        reads,
                        revision,
                        idempotency,
                    },
                })
            })
            .collect()
    };
    read().map_err(|source| PublishManifestError {
        source: Some(source.into()),
        ..PublishManifestError::new(
            PublishManifestErrorType::PackageManifest,
            format!("read compiled operations of {}", manifest.package.id),
        )
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use wamn_test_infrastructure::operations::sealed;

    use super::*;

    fn fixture_route(reference: &str) -> RouteContract {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/platform_fixture");
        let bytes = std::fs::read(wamn_codegen::package_manifest_path(&root))
            .expect("read the compiled platform fixture");
        let manifest = wamn_component_policy::PackageManifest::from_slice(&bytes)
            .expect("parse the compiled platform fixture");
        let mut contracts =
            super::route_contracts(&BTreeMap::from([(manifest.package.id.clone(), manifest)]))
                .expect("collect the fixture route contracts");
        contracts
            .remove(&(
                "platform_fixture".parse().unwrap(),
                sealed(reference).into(),
            ))
            .expect("the fixture operation has a contract")
    }

    fn relations(names: &[(&str, &str)]) -> BTreeSet<ServingRelation> {
        names
            .iter()
            .map(|(schema, relation)| ServingRelation {
                schema: (*schema).to_owned(),
                relation: (*relation).to_owned(),
            })
            .collect()
    }

    /// A read contract names its relations.
    /// A `get` contract names a revision field only when its model declares one.
    #[test]
    fn a_read_route_carries_its_relations_and_a_get_its_revision() {
        let get = fixture_route("platform-fixture:widget/get");
        assert_eq!(get.type_, OperationType::Get);
        assert_eq!(get.revision(), Some("edit_version"));
        assert_eq!(get.reads(), &relations(&[("inventory", "widget")]));

        let query = fixture_route("platform-fixture:widget/query");
        assert_eq!(
            (query.type_, query.revision()),
            (OperationType::Query, None)
        );
        assert_eq!(query.reads(), &relations(&[("inventory", "widget")]));

        let projection = fixture_route("platform-fixture:widget/list");
        assert_eq!(projection.reads(), &relations(&[("inventory", "widget")]));

        let write = fixture_route("platform-fixture:widget/hold");
        assert_eq!((write.reads(), write.revision()), (&BTreeSet::new(), None));
    }

    /// A read and a keyless write name no idempotency field.
    #[test]
    fn a_read_and_a_keyless_write_have_no_idempotency_field() {
        let get = fixture_route("platform-fixture:widget/get");
        assert_eq!(get.idempotency, None);
        let archive = fixture_route("platform-fixture:widget/archive");
        assert_eq!(archive.idempotency, None);
    }
}
