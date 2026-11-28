use super::{
    AdmittedComponent, BTreeMap, BTreeSet, ComponentConnection, ComponentConnectionRequirement,
    ComponentConnectionType, ComponentDescriptor, ComponentProjectionError,
    ComponentProjectionErrorType, ConnectionTypeDescriptor,
};
use wamn_package::manifest::source_name::SourceName;
use wamn_package::registered_operation::RegisteredOperation;

type ExpectedOperations<'a> = BTreeMap<RegisteredOperation, (&'a SourceName, bool)>;

/// Bind result signing only from the package's verified typed result fields.
pub(super) fn bind_signed_file_results(
    component: &mut ComponentDescriptor,
    manifest: &wamn_component_policy::PackageManifest,
) -> Result<(), ComponentProjectionError> {
    use wamn_package::manifest::ResultClass;
    use wamn_package::{
        SIGNED_FILE_READS, SignedFileField, SignedFileReads, SignedFileResultClass,
    };

    let invalid = |detail: String| {
        ComponentProjectionError::new(
            ComponentProjectionErrorType::StatementContractInvalid,
            detail,
        )
    };
    for (export, operation) in &mut component.operations {
        let result = manifest
            .custom_operations
            .iter()
            .find_map(|(name, declaration)| {
                let canonical =
                    wamn_package::manifest::canonical_operation_identity(&manifest.package, name)
                        .ok()?;
                (canonical.as_str() == export)
                    .then_some(declaration.result.as_ref())
                    .flatten()
            });
        let reads = result
            .filter(|result| !result.signed_reads.is_empty())
            .map(|result| SignedFileReads {
                class: match result.class {
                    ResultClass::One => SignedFileResultClass::One,
                    ResultClass::OptionalOne => SignedFileResultClass::OptionalOne,
                    ResultClass::BoundedList => SignedFileResultClass::BoundedList,
                    ResultClass::Page => SignedFileResultClass::Page,
                },
                fields: result
                    .signed_reads
                    .iter()
                    .map(|(path, read)| SignedFileField {
                        path: path.clone(),
                        nullable: result
                            .fields
                            .iter()
                            .find(|field| field.path == *path)
                            .expect("the package condition requires the signed result field")
                            .nullable,
                        read: read.clone(),
                    })
                    .collect(),
            });
        for port in &operation.output_ports {
            if port.schema.schema.get(SIGNED_FILE_READS).is_some() {
                return Err(invalid(format!(
                    "{export} must declare signed_reads in its package result, not in its component schema"
                )));
            }
        }
        if let Some(reads) = reads {
            let main = operation
                .output_ports
                .iter_mut()
                .find(|port| port.name == "main")
                .ok_or_else(|| {
                    invalid(format!(
                        "{export} signed result requires a main output port"
                    ))
                })?;
            let schema = main.schema.schema.as_object_mut().ok_or_else(|| {
                invalid(format!("{export} signed result requires an object schema"))
            })?;
            schema.insert(
                SIGNED_FILE_READS.into(),
                serde_json::to_value(reads).expect("verified signed file metadata serializes"),
            );
            wamn_component_policy::signed_file_reads(operation)
                .map_err(|error| invalid(format!("{export}: {error}")))?;
        }
    }
    Ok(())
}

/// Translate one admitted connection into its platform-owned portable record.
///
/// This is the single place a declared alias becomes connection SEMANTICS. The
/// descriptor is minted from the platform's own constructor, never authored, so
/// field ownership and credential injection cannot be widened by a declaration.
pub fn portable_requirement(
    component_digest: &wamn_digest::Digest,
    connection: &ComponentConnection,
    store_alias: &wamn_package::canonical_name::CanonicalName,
) -> ComponentConnectionRequirement {
    let descriptor = match connection.requirement_type {
        ComponentConnectionType::Http => ConnectionTypeDescriptor::http_v1(),
        ComponentConnectionType::Blobstore => ConnectionTypeDescriptor::blobstore_v1(),
    };
    ComponentConnectionRequirement::new(*component_digest, store_alias.clone(), descriptor)
}

/// The exports among `selected` whose request element transaction the host begins, as
/// the package manifest declares them.
pub(super) fn host_transaction_exports(
    manifest: &wamn_component_policy::PackageManifest,
    selected: &BTreeSet<RegisteredOperation>,
) -> Result<BTreeSet<RegisteredOperation>, ComponentProjectionError> {
    let mut exports = BTreeSet::new();
    for local_operation in manifest.host_transaction_operations().map_err(|error| {
        ComponentProjectionError::new(
            ComponentProjectionErrorType::StatementOperationMismatch,
            error.to_string(),
        )
    })? {
        let operation = wamn_package::manifest::canonical_operation_identity(
            &manifest.package,
            &local_operation,
        )
        .map_err(|error| {
            ComponentProjectionError::new(
                ComponentProjectionErrorType::StatementOperationMismatch,
                format!("operation {local_operation:?} is not canonical: {error}"),
            )
        })?;
        if selected.contains(&operation) {
            exports.insert(operation);
        }
    }
    Ok(exports)
}

/// The manifest operations one pushed component is expected to serve, or the
/// refusal when its exports and the manifest disagree.
///
/// The manifest is the package's own declaration of ITS components -- the
/// data component groups whose operations it registers. A platform palette
/// node (`label-render`, `blob-put`: one `wamn:node` handler, no registered
/// operation) is not the package's to declare, so a component ABSENT from the
/// manifest is admitted iff it registers no manifest operation, with an empty
/// expected set (RULED `wamn-362o.40`). A component that declares a registered
/// operation must be a manifest member, as before: that is the fence against
/// a stranger serving the package's operations.
///
/// ABSENT FROM THE MANIFEST DOES NOT MEAN UNEXAMINED. The palette node's
/// identity and posture are governed on the same push: its imports pass the
/// project allowlist and the platform import registry's posture
/// (`wamn_component_policy::analyze_project`), and its declared exports are
/// validated against the component bytes ([`super::validate_component_admission`])
/// before this function runs. This branch only
/// declines to look for manifest operations that, by construction, it does
/// not serve; it is not a bypass of admission.
pub(super) fn validate_component_operation_assignment(
    manifest: &wamn_component_policy::PackageManifest,
    component: &ComponentDescriptor,
    expected: &ExpectedOperations<'_>,
) -> Result<BTreeSet<RegisteredOperation>, ComponentProjectionError> {
    if !manifest
        .components
        .contains_key(component.component.as_str())
    {
        let registered = component
            .operations
            .iter()
            .filter_map(|(export, declared)| {
                declared
                    .registered_operation
                    .as_ref()
                    .map(|registered| format!("{export} -> {registered}"))
            })
            .collect::<Vec<_>>();
        if registered.is_empty() {
            return Ok(BTreeSet::new());
        }
        return Err(ComponentProjectionError::new(
            ComponentProjectionErrorType::StatementComponentMismatch,
            format!(
                "component {:?} is absent from the package manifest yet registers manifest operations: {registered:?}",
                component.component
            ),
        ));
    }
    let misassigned = component
        .operations
        .keys()
        .filter(|export| {
            expected
                .get(export.as_str())
                .is_some_and(|(owner, _)| owner.as_str() != component.component.as_str())
        })
        .collect::<Vec<_>>();
    if !misassigned.is_empty() {
        return Err(ComponentProjectionError::new(
            ComponentProjectionErrorType::StatementComponentMismatch,
            format!(
                "component {:?} exports manifest operations assigned elsewhere: {misassigned:?}",
                component.component
            ),
        ));
    }

    let expected_component_operations = expected
        .iter()
        .filter(|(_, (owner, _))| owner.as_str() == component.component.as_str())
        .map(|(operation, _)| operation.clone())
        .collect::<BTreeSet<_>>();
    let missing = expected_component_operations
        .iter()
        .filter(|operation| !component.operations.contains_key(operation.as_str()))
        .collect::<Vec<_>>();
    let unexpected_public = component
        .operations
        .iter()
        .filter_map(|(export, declared)| {
            declared
                .registered_operation
                .as_ref()
                .filter(|_| !expected_component_operations.contains(export.as_str()))
                .map(|_| export)
        })
        .collect::<Vec<_>>();
    if !missing.is_empty() || !unexpected_public.is_empty() {
        return Err(ComponentProjectionError::new(
            ComponentProjectionErrorType::StatementOperationMismatch,
            format!(
                "component {:?} differs from its manifest operation set: missing={missing:?}, unexpected-public={unexpected_public:?}",
                component.component
            ),
        ));
    }
    for operation in &expected_component_operations {
        let declared = &component.operations[operation.as_str()];
        let expected_registration = expected[operation].1.then_some(operation);
        if declared.registered_operation.as_ref() != expected_registration {
            return Err(ComponentProjectionError::new(
                ComponentProjectionErrorType::StatementOperationMismatch,
                format!(
                    "component {:?} export {operation:?} registered-operation is {:?}, expected {expected_registration:?}",
                    component.component, declared.registered_operation,
                ),
            ));
        }
    }
    Ok(expected_component_operations)
}

pub(super) fn expected_operation_contracts(
    manifest: &wamn_component_policy::PackageManifest,
) -> Result<ExpectedOperations<'_>, ComponentProjectionError> {
    let default_component = (manifest.components.len() == 1).then(|| {
        manifest
            .components
            .keys()
            .next()
            .expect("one component exists")
    });
    let mut expected = BTreeMap::new();
    for (model, declaration) in &manifest.models {
        for (action, operation) in &declaration.operations {
            let local_operation = wamn_package::local_operation::LocalOperation::try_from(format!(
                "{model}.{}",
                action.as_str()
            ))
            .map_err(|error| {
                ComponentProjectionError::new(
                    ComponentProjectionErrorType::StatementOperationMismatch,
                    error.to_string(),
                )
            })?;
            insert_expected_operation(
                manifest,
                &mut expected,
                &local_operation,
                operation.component.as_ref().or(default_component),
                true,
            )?;
        }
    }
    for (local_operation, operation) in &manifest.custom_operations {
        insert_expected_operation(
            manifest,
            &mut expected,
            local_operation,
            operation.component.as_ref().or(default_component),
            operation.visibility() == wamn_package::manifest::OperationVisibility::Public,
        )?;
    }
    Ok(expected)
}

fn insert_expected_operation<'a>(
    manifest: &wamn_component_policy::PackageManifest,
    expected: &mut ExpectedOperations<'a>,
    local_operation: &wamn_package::local_operation::LocalOperation,
    component: Option<&'a SourceName>,
    public: bool,
) -> Result<(), ComponentProjectionError> {
    let component = component.ok_or_else(|| {
        ComponentProjectionError::new(
            ComponentProjectionErrorType::StatementOperationMismatch,
            format!("operation {local_operation:?} has no component assignment"),
        )
    })?;
    let operation =
        wamn_package::manifest::canonical_operation_identity(&manifest.package, local_operation)
            .map_err(|error| {
                ComponentProjectionError::new(
                    ComponentProjectionErrorType::StatementOperationMismatch,
                    format!("operation {local_operation:?} is not canonical: {error}"),
                )
            })?;
    match expected.entry(operation) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            entry.insert((component, public));
            Ok(())
        }
        std::collections::btree_map::Entry::Occupied(entry) => {
            let operation = entry.key();
            Err(ComponentProjectionError::new(
                ComponentProjectionErrorType::StatementOperationMismatch,
                format!("operation {operation:?} occurs more than once in the package manifest"),
            ))
        }
    }
}

pub(super) fn ensure_component_package_matches(
    component: &AdmittedComponent,
    package: &wamn_package::PackageCoordinate,
) -> anyhow::Result<()> {
    if &component.target.package_id != package.package_id()
        || &component.target.package_version != package.package_version()
    {
        return Err(ComponentProjectionError::new(
            ComponentProjectionErrorType::PackageCoordinateMismatch,
            format!(
                "declaration names {}@{} but package directory names {}@{}",
                component.target.package_id,
                component.target.package_version,
                package.package_id(),
                package.package_version()
            ),
        )
        .into());
    }
    Ok(())
}
