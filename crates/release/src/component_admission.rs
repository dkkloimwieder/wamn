//! Admit exact component bytes, and publish one digest-addressed OCI layer.
//!
//! Package admission validates local bytes against their package and declaration.
//! Publication uses stock `push_component` when the registry lacks the component's byte tag.

pub(super) mod plan;
use plan::{
    bind_signed_file_results, expected_operation_contracts, host_transaction_exports,
    validate_component_operation_assignment,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anyhow::Context as _;
use wamn_component_policy::{ComponentAdmission, ComponentAdmissionRequest, ComponentDescriptor};
use wamn_package::ComponentDeclaration;

/// Stable prefix for package/component projection refusals.
pub const COMPONENT_PROJECTION_REFUSAL: &str = "component-projection-refused";

/// Remedy-distinct projector refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentProjectionErrorType {
    StatementContractInvalid,
    StatementOperationMismatch,
    StatementComponentMismatch,
}

impl ComponentProjectionErrorType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StatementContractInvalid => "statement-contract-invalid",
            Self::StatementOperationMismatch => "statement-operation-mismatch",
            Self::StatementComponentMismatch => "statement-component-mismatch",
        }
    }
}

/// Contextual refusal from component admission.
#[derive(Debug)]
pub struct ComponentProjectionError {
    type_: ComponentProjectionErrorType,
    detail: String,
}

impl ComponentProjectionError {
    fn new(type_: ComponentProjectionErrorType, detail: impl Into<String>) -> Self {
        Self {
            type_,
            detail: detail.into(),
        }
    }

    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for ComponentProjectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{COMPONENT_PROJECTION_REFUSAL} ({}): {}",
            self.type_.as_str(),
            self.detail
        )
    }
}

impl std::error::Error for ComponentProjectionError {}

/// Admit component bytes and bind the component to the package's operation contract.
pub(crate) fn admit(
    engine: &dyn ComponentAdmission,
    package_manifest: &wamn_component_policy::PackageManifest,
    component_bytes: &[u8],
    declaration: ComponentDeclaration,
    admitted_platform_packages: BTreeSet<String>,
    base_digests: BTreeSet<wamn_digest::Digest>,
) -> anyhow::Result<ComponentDescriptor> {
    wamn_component_policy::validate_app_member(component_bytes)
        .context("refuse application-owned entry authority")?;
    let handlers = package_manifest
        .custom_operations
        .iter()
        .filter(|(_, op)| op.type_ == wamn_package::OperationType::EventHandler)
        .map(|(name, _)| {
            wamn_package::manifest::canonical_operation_identity(&package_manifest.package, name)
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut admitted = engine.admit_with_handlers(
        component_bytes,
        ComponentAdmissionRequest {
            declaration,
            admitted_platform_packages,
            base_digests,
        },
        &handlers,
    )?;
    let expected = expected_operation_contracts(package_manifest)?;
    let selected = validate_component_operation_assignment(package_manifest, &admitted, &expected)?;
    let host_transactions = host_transaction_exports(package_manifest, &selected)?;
    for (name, operation) in &mut admitted.operations {
        operation.host_transaction = host_transactions.contains(name.as_str());
    }
    bind_signed_file_results(&mut admitted, package_manifest)
        .context("bind package signed file results")?;
    for connection in &admitted.connections {
        connection
            .store_alias
            .name()
            .context("package admission requires concrete connection aliases")?;
    }
    for connection in &mut admitted.connections {
        let alias = connection
            .store_alias
            .name()
            .context("package connection needs a fixed alias")?;
        let declaration = package_manifest
            .connections
            .get(alias)
            .with_context(|| format!("package declares no connection {alias}"))?;
        connection.mode = match declaration.mode {
            wamn_package::manifest::ConnectionMode::Read => wamn_package::ConnectionMode::Read,
            wamn_package::manifest::ConnectionMode::Write => wamn_package::ConnectionMode::Write,
        };
    }
    admitted
        .connections
        .sort_by(|left, right| left.store_alias.cmp(&right.store_alias));
    Ok(admitted)
}

#[cfg(test)]
mod tests {
    use wamn_component_policy::AdmittedComponentOperation;

    use super::*;

    #[test]
    fn handlers_use_the_declared_transaction() {
        let mut manifest = overlay_manifest();
        let selected = expected_operation_contracts(&manifest)
            .unwrap()
            .into_keys()
            .collect();
        let transactions = host_transaction_exports(&manifest, &selected).unwrap();
        let (name, handler) = manifest.custom_operations.iter_mut().next().unwrap();
        let export =
            wamn_package::manifest::canonical_operation_identity(&manifest.package, name).unwrap();
        assert!(transactions.contains(&export));
        handler.statements.clear();
        handler.relations.clear();
        handler.connection = None;
        assert!(
            host_transaction_exports(&manifest, &selected)
                .unwrap()
                .contains(&export)
        );
        manifest
            .custom_operations
            .values_mut()
            .next()
            .unwrap()
            .transaction = None;
        assert!(
            !host_transaction_exports(&manifest, &selected)
                .unwrap()
                .contains(&export)
        );
    }

    #[test]
    fn private_manifest_operation_cannot_cross_component_ownership() {
        let mut document: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/observer_package/generated/wamn.json"
        ))
        .expect("fixture observer manifest is JSON");
        let primary = "observer_fixture";
        for model in document["models"]
            .as_object_mut()
            .expect("models is an object")
            .values_mut()
        {
            for operation in model["operations"]
                .as_object_mut()
                .expect("model operations is an object")
                .values_mut()
            {
                operation["component"] = serde_json::json!(primary);
            }
        }
        for operation in document["custom_operations"]
            .as_object_mut()
            .expect("custom operations is an object")
            .values_mut()
        {
            operation["component"] = serde_json::json!(primary);
        }
        document["connections"] = serde_json::json!({"secondary-only":{"interface":"wamn:connection/http@0.1.0","mode":"write"}});
        document["components"]["secondary"] = serde_json::json!({});
        document["custom_operations"]["audit.observe"]["component"] =
            serde_json::json!("secondary");
        let manifest: wamn_component_policy::PackageManifest =
            serde_json::from_value(document).expect("two-component manifest parses");
        let operation = "observer-fixture:audit/observe@3.0.0".parse().unwrap();
        let component = ComponentDescriptor {
            connections: Vec::new(),
            embedded_bases: BTreeSet::new(),
            component: primary.parse().unwrap(),
            interface_version: "0.1.0".parse().unwrap(),
            operations: BTreeMap::from([(
                operation,
                AdmittedComponentOperation {
                    committed_result_schema: None,
                    registered_operation: None,
                    host_transaction: false,
                    input_ports: Vec::new(),
                    output_ports: Vec::new(),
                    parameters: Vec::new(),
                },
            )]),
            component_digest: (format!("sha256:{}", "e".repeat(64)))
                .parse::<wamn_digest::Digest>()
                .unwrap(),
            imports: Vec::new(),
            imports_fingerprint: (format!("sha256:{}", "f".repeat(64)))
                .parse::<wamn_digest::Digest>()
                .unwrap(),
            effects: Vec::new(),
        };
        let expected =
            expected_operation_contracts(&manifest).expect("operation contract coordinates derive");

        let error = validate_component_operation_assignment(&manifest, &component, &expected)
            .expect_err("a private export assigned to another component was accepted");

        assert_eq!(
            error.type_,
            ComponentProjectionErrorType::StatementComponentMismatch
        );
    }

    #[test]
    fn signed_file_result_metadata_is_bound_from_the_package_only() {
        let mut manifest = overlay_manifest();
        let declaration = manifest.custom_operations.get_mut("audit.observe").unwrap();
        declaration.type_ = wamn_package::OperationType::Projection;
        declaration.role = None;
        declaration.topics = None;
        declaration.visibility = wamn_package::manifest::OperationVisibility::Public;
        declaration.permission = Some("audit.observe".parse().unwrap());
        declaration
            .errors
            .get_or_insert_default()
            .push("permission_denied".parse().unwrap());
        declaration.result = Some(
            serde_json::from_value(serde_json::json!({
                "class": "one", "fields": [{"path": "document", "type": "uuid", "nullable": false}],
                "signed_reads": {"document": {"lifetime_seconds": 12}}
            }))
            .unwrap(),
        );
        let export = wamn_package::manifest::canonical_operation_identity(
            &manifest.package,
            &"audit.observe".parse().unwrap(),
        )
        .unwrap();
        let mut component = stranger("observer_fixture", Some(&export));
        let (_, mut operation) = component.operations.pop_first().unwrap();
        operation
            .output_ports
            .push(wamn_component_policy::AdmittedComponentPort {
                name: "main".parse().unwrap(),
                schema: wamn_component_policy::ComponentSchema {
                    schema: serde_json::json!({"type": "array"}),
                },
            });
        component
            .operations
            .insert(export.clone().into(), operation);
        super::bind_signed_file_results(&mut component, &manifest).unwrap();
        let reads =
            wamn_component_policy::signed_file_reads(&component.operations[export.as_str()])
                .unwrap()
                .unwrap();

        assert_eq!(reads.fields[0].read.lifetime_seconds().unwrap(), 12);
        assert!(!reads.fields[0].nullable);
        // A component cannot add its own signing authority through an annotation.
        assert!(super::bind_signed_file_results(&mut component, &manifest).is_err());
        component
            .operations
            .get_mut(export.as_str())
            .unwrap()
            .output_ports[0]
            .schema
            .schema
            .as_object_mut()
            .unwrap()
            .remove(wamn_package::SIGNED_FILE_READS);
        manifest
            .custom_operations
            .get_mut("audit.observe")
            .unwrap()
            .result
            .as_mut()
            .unwrap()
            .signed_reads
            .get_mut("document")
            .unwrap()
            .lifetime_seconds = Some(901);
        assert!(super::bind_signed_file_results(&mut component, &manifest).is_err());
    }

    fn overlay_manifest() -> wamn_component_policy::PackageManifest {
        serde_json::from_str(include_str!(
            "../tests/fixtures/observer_package/generated/wamn.json"
        ))
        .expect("fixture observer manifest parses")
    }

    /// A component absent from the manifest, exporting one handler and
    /// registering nothing: the palette-node shape.
    fn stranger(
        name: &str,
        registered: Option<&wamn_package::registered_operation::RegisteredOperation>,
    ) -> ComponentDescriptor {
        ComponentDescriptor {
            connections: Vec::new(),
            embedded_bases: BTreeSet::new(),
            component: name.parse().unwrap(),
            interface_version: "0.1.0".parse().unwrap(),
            operations: BTreeMap::from([(
                "wamn:node/handler@0.2.0".parse().unwrap(),
                AdmittedComponentOperation {
                    committed_result_schema: None,
                    registered_operation: registered.cloned(),
                    host_transaction: false,
                    input_ports: Vec::new(),
                    output_ports: Vec::new(),
                    parameters: Vec::new(),
                },
            )]),
            component_digest: (format!("sha256:{}", "a".repeat(64)))
                .parse::<wamn_digest::Digest>()
                .unwrap(),
            imports: Vec::new(),
            imports_fingerprint: (format!("sha256:{}", "b".repeat(64)))
                .parse::<wamn_digest::Digest>()
                .unwrap(),
            effects: Vec::new(),
        }
    }

    /// A platform palette node outside the manifest serves no manifest operations.
    #[test]
    fn palette_node_absent_from_the_manifest_serves_no_manifest_operation() {
        let manifest = overlay_manifest();
        assert!(!manifest.components.contains_key("label-render"));
        let expected =
            expected_operation_contracts(&manifest).expect("operation contract coordinates derive");

        let served = validate_component_operation_assignment(
            &manifest,
            &stranger("label-render", None),
            &expected,
        )
        .expect("an unregistered palette node is admitted without manifest membership");

        assert!(
            served.is_empty(),
            "a palette node serves no manifest operation: {served:?}"
        );
    }

    /// Only a manifest member can serve the package's operations.
    #[test]
    fn stranger_registering_a_manifest_operation_is_refused_on_membership() {
        let manifest = overlay_manifest();
        let expected =
            expected_operation_contracts(&manifest).expect("operation contract coordinates derive");
        let registered = expected
            .keys()
            .next()
            .expect("the manifest registers operations")
            .clone();

        let error = validate_component_operation_assignment(
            &manifest,
            &stranger("stranger", Some(&registered)),
            &expected,
        )
        .expect_err("a stranger registering a manifest operation was admitted");

        assert_eq!(
            error.type_,
            ComponentProjectionErrorType::StatementComponentMismatch
        );
    }
}
