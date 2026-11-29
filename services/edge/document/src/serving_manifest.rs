//! The serving manifest for one edge release.
//!
//! The manifest names exact packages, component digests, routes, export
//! permissions, and route attachments. Each component carries its package
//! and admitted descriptor. A route calls one component export.
//!
//! The edge takes its project and environment from its configuration.
//! The manifest digest stays the same across environments.
//!
//! The manifest digest is the SHA-256 of its RFC 8785 canonical JSON.
//! Sets and maps give the collections a fixed order.

use wamn_package::canonical_name::CanonicalName;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::CatalogIdentityError;
use wamn_component_policy::{AdmittedComponent, ComponentDescriptor};
use wamn_package::{
    AttachmentTarget, AttachmentType, ComponentConnection, OperationType, PackageCoordinate,
    ServingAttachment, parse_attachment_auth_policy, validate_canonical_operation_for_package,
};
use wamn_routes::{HostAttachment, HostRouteSet};

/// The only serving-manifest format admitted by this revision.
pub const SERVING_MANIFEST_FORMAT_VERSION: u32 = 13;

/// Stable refusal literal for a serving-manifest format this reader will not admit.
pub const UNSUPPORTED_SERVING_MANIFEST_VERSION_REFUSAL: &str =
    "unsupported-serving-manifest-version";

/// File name of the canonical serving manifest in an edge bundle.
pub const RELEASE_MANIFEST_FILE_NAME: &str = "manifest.json";

/// Maximum size of a serving manifest in bytes.
pub const MAX_SERVING_MANIFEST_BYTES: usize = 1024 * 1024;

/// The exact packages of one application release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ServingRelease {
    pub packages: BTreeSet<PackageCoordinate>,
}

/// One immutable component artifact in the release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ServingComponent {
    pub package_id: wamn_package::PackageName,
    /// The admitted descriptor of this component, including its name,
    /// interface version and byte digest.
    pub descriptor: ComponentDescriptor,
}

/// Components order by package, name, interface version, digest and
/// operations. A descriptor holds JSON values, which have no order, so the
/// order of two components with equal other fields is the order of their
/// descriptors' canonical bytes.
impl Ord for ServingComponent {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (
            &self.package_id,
            &self.descriptor.component,
            &self.descriptor.interface_version,
            &self.descriptor.component_digest,
        )
            .cmp(&(
                &other.package_id,
                &other.descriptor.component,
                &other.descriptor.interface_version,
                &other.descriptor.component_digest,
            ))
            .then_with(|| {
                let bytes = |descriptor: &ComponentDescriptor| {
                    wamn_digest::canonical_json_bytes(
                        &serde_json::to_value(descriptor).expect("a descriptor serializes"),
                    )
                };
                bytes(&self.descriptor).cmp(&bytes(&other.descriptor))
            })
    }
}

impl PartialOrd for ServingComponent {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl ServingComponent {
    /// Project one admitted component.
    ///
    /// An application's components compose at build into one component, so a
    /// call to a base is a component-model call inside these bytes. The host
    /// lends every member the same operation transaction. The descriptor is
    /// `fact` with its `connections`.
    pub fn project(fact: &AdmittedComponent, connections: Vec<ComponentConnection>) -> Self {
        Self {
            package_id: fact.target.package_id.clone(),
            descriptor: ComponentDescriptor::new(fact.clone(), connections),
        }
    }
}

/// One component export that a route calls once, with no graph walk.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ServingRoute {
    pub package_id: wamn_package::PackageName,
    pub component: CanonicalName,
    pub operation: CanonicalName,
    #[serde(rename = "type")]
    pub type_: OperationType,
    /// The model relations that a read of this route reads, from the
    /// `relations` of its generated contract. A history table stands for its
    /// model relation, whose version changes in the same transaction. A route
    /// of another type reads none.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub reads: BTreeSet<ServingRelation>,
    /// The result field that carries the record revision of a `get`, from
    /// `record.revision_field` of its generated contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// The input request element field that carries the idempotency key, such as
    /// `value.idempotency_key`, from the generated input contract. A route
    /// without one keys its claims by the request element `request_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency: Option<String>,
}

/// One relation of a project database, by schema and name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ServingRelation {
    pub schema: String,
    pub relation: String,
}

/// Project authored route attachments into the manifest.
pub fn route_attachments(
    authored: BTreeMap<CanonicalName, ServingAttachment>,
) -> BTreeMap<CanonicalName, RouteAttachment> {
    authored
        .into_iter()
        .map(|(id, attachment)| {
            let AttachmentTarget::Route {
                component,
                operation,
            } = attachment.target;
            (
                id,
                RouteAttachment {
                    type_: attachment.type_,
                    package_id: attachment.package_id,
                    component,
                    operation,
                    definition: attachment.definition,
                    auth_policy: attachment.auth_policy,
                    registered_operation: attachment.registered_operation,
                },
            )
        })
        .collect()
}

/// One release attachment that calls one component export through a route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct RouteAttachment {
    #[serde(rename = "type")]
    pub type_: AttachmentType,
    pub package_id: wamn_package::PackageName,
    pub component: CanonicalName,
    pub operation: CanonicalName,
    pub definition: Value,
    pub auth_policy: Value,
    /// Exact operation authority selected by this attachment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_operation: Option<wamn_package::registered_operation::RegisteredOperation>,
}

/// One borrowed route attachment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AttachmentRef<'a> {
    Route(&'a RouteAttachment),
}

impl<'a> AttachmentRef<'a> {
    pub fn attachment_type(self) -> AttachmentType {
        match self {
            Self::Route(attachment) => attachment.type_,
        }
    }

    pub fn package_id(self) -> &'a wamn_package::PackageName {
        match self {
            Self::Route(attachment) => &attachment.package_id,
        }
    }

    pub fn definition(self) -> &'a Value {
        match self {
            Self::Route(attachment) => &attachment.definition,
        }
    }

    pub fn auth_policy(self) -> &'a Value {
        match self {
            Self::Route(attachment) => &attachment.auth_policy,
        }
    }

    pub fn registered_operation(
        self,
    ) -> Option<&'a wamn_package::registered_operation::RegisteredOperation> {
        match self {
            Self::Route(attachment) => attachment.registered_operation.as_ref(),
        }
    }

    /// The route that this attachment calls.
    pub fn target(self) -> AttachmentTarget {
        match self {
            Self::Route(attachment) => AttachmentTarget::Route {
                component: attachment.component.clone(),
                operation: attachment.operation.clone(),
            },
        }
    }
}

/// One attachment a release serves: authored by a package, or a fixed host
/// route of the platform.
#[derive(Debug, Clone, Copy)]
pub enum ServedAttachment<'a> {
    Authored(AttachmentRef<'a>),
    Host(&'static HostAttachment),
}

impl<'a> ServedAttachment<'a> {
    pub fn attachment_type(self) -> AttachmentType {
        match self {
            Self::Authored(attachment) => attachment.attachment_type(),
            Self::Host(attachment) => attachment.attachment_type(),
        }
    }

    pub fn definition(self) -> &'a Value {
        match self {
            Self::Authored(attachment) => attachment.definition(),
            Self::Host(attachment) => &attachment.definition,
        }
    }

    pub fn auth_policy(self) -> &'a Value {
        match self {
            Self::Authored(attachment) => attachment.auth_policy(),
            Self::Host(attachment) => &attachment.auth_policy,
        }
    }

    pub fn registered_operation(
        self,
    ) -> Option<&'a wamn_package::registered_operation::RegisteredOperation> {
        match self {
            Self::Authored(attachment) => attachment.registered_operation(),
            Self::Host(attachment) => attachment.registered_operation(),
        }
    }
}

/// The complete release document for one application.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ServingManifest {
    pub format_version: u32,
    pub release: ServingRelease,
    pub components: BTreeSet<ServingComponent>,
    pub routes: BTreeSet<ServingRoute>,
    /// The attachments that call a route.
    pub attachments: BTreeMap<CanonicalName, RouteAttachment>,
    /// The fixed host route sets this release serves
    /// (docs/architecture/execution.md#host-run-routes). The platform builds
    /// their routes, so the manifest names only the sets.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub host_routes: BTreeSet<HostRouteSet>,
}

impl ServingManifest {
    /// Resolve the manifest's admitted component facts for one project environment.
    pub fn admitted_components(
        &self,
        project_env_key: &wamn_registry::ProjectEnvKey,
    ) -> Result<Vec<AdmittedComponent>, CatalogIdentityError> {
        self.components
            .iter()
            .map(|component| {
                let version = if component.package_id.as_str() == wamn_package::PALETTE_PACKAGE_ID {
                    wamn_package::PALETTE_PACKAGE_VERSION
                        .parse()
                        .expect("fixed palette package version")
                } else {
                    self.release
                        .packages
                        .iter()
                        .find(|package| package.package_id() == &component.package_id)
                        .ok_or_else(|| CatalogIdentityError::InvalidDefinition {
                            message: "component package absent from release".to_owned(),
                        })?
                        .package_version()
                        .clone()
                };
                let target = wamn_component_policy::ComponentPackageCoordinate::new(
                    project_env_key,
                    component.package_id.clone(),
                    version,
                )?;
                Ok(component.descriptor.clone().into_admitted(target).component)
            })
            .collect()
    }

    /// Whether this operation returns short-lived signed file reads.
    pub fn signs_file_results(
        &self,
        package: &wamn_package::PackageName,
        component: &CanonicalName,
        operation: &CanonicalName,
    ) -> bool {
        self.components
            .iter()
            .find(|served| {
                &served.package_id == package && &served.descriptor.component == component
            })
            .and_then(|served| served.descriptor.operations.get(operation))
            .is_some_and(|operation| {
                operation.output_ports.iter().any(|port| {
                    port.schema
                        .schema
                        .get(wamn_package::SIGNED_FILE_READS)
                        .is_some()
                })
            })
    }

    /// One route attachment by id.
    pub fn attachment(&self, id: &CanonicalName) -> Option<AttachmentRef<'_>> {
        self.attachments.get(id).map(AttachmentRef::Route)
    }

    /// The route that calls `operation` of `component` in package `package_id`.
    pub fn route(
        &self,
        package_id: &wamn_package::PackageName,
        component: &CanonicalName,
        operation: &CanonicalName,
    ) -> Option<&ServingRoute> {
        self.routes.iter().find(|route| {
            &route.package_id == package_id
                && &route.component == component
                && &route.operation == operation
        })
    }

    /// One host route of a set this release serves, by attachment id.
    pub fn host_attachment(&self, id: &CanonicalName) -> Option<&'static HostAttachment> {
        self.host_routes.iter().find_map(|set| set.attachment(id))
    }

    /// One attachment that this release serves: an authored attachment or
    /// a host route.
    pub fn served_attachment(&self, id: &CanonicalName) -> Option<ServedAttachment<'_>> {
        self.attachment(id)
            .map(ServedAttachment::Authored)
            .or_else(|| self.host_attachment(id).map(ServedAttachment::Host))
    }

    /// The RFC 8785 canonical bytes that the edge reads.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        wamn_digest::canonical_json_bytes(&self.as_value())
    }

    /// The content digest over [`Self::canonical_bytes`].
    pub fn digest(&self) -> wamn_digest::Digest {
        wamn_digest::canonical_json_sha256(&self.as_value())
    }

    /// Admit only canonical bytes in the current format.
    ///
    /// The reader reports unsupported versions before it decodes the fields.
    pub fn from_canonical_bytes(
        bytes: &[u8],
    ) -> Result<(Self, wamn_digest::Digest), CatalogIdentityError> {
        within_delivery_limit(bytes.len())?;
        let document = serde_json::from_slice::<Value>(bytes).map_err(|error| {
            CatalogIdentityError::InvalidDefinition {
                message: format!("serving manifest JSON is invalid: {error}"),
            }
        })?;
        validate_format_version(&document)?;
        let manifest = serde_json::from_value::<Self>(document.clone()).map_err(|error| {
            CatalogIdentityError::InvalidDefinition {
                message: format!("serving manifest JSON is invalid: {error}"),
            }
        })?;
        manifest.validate()?;
        if manifest.as_value() != document || wamn_digest::canonical_json_bytes(&document) != bytes
        {
            return Err(CatalogIdentityError::NonCanonicalJson);
        }
        let digest = wamn_digest::canonical_json_sha256(&document);
        Ok((manifest, digest))
    }

    fn as_value(&self) -> Value {
        serde_json::to_value(self).expect("serving manifest serializes")
    }

    fn validate(&self) -> Result<(), CatalogIdentityError> {
        if self.release.packages.is_empty() {
            return invalid("an effective release must contain at least one exact package pair");
        }
        let mut package_versions = BTreeMap::new();
        for package in &self.release.packages {
            if package.package_id().as_str() == wamn_package::PALETTE_PACKAGE_ID {
                return invalid("the platform palette is not an application package");
            }

            if package_versions
                .insert(package.package_id(), package.package_version())
                .is_some()
            {
                return Err(CatalogIdentityError::DuplicateMember {
                    field: "release-packages",
                    id: package.package_id().to_string(),
                });
            }
        }

        let mut component_names = BTreeSet::new();
        for component in &self.components {
            let descriptor = &component.descriptor;
            if !component_names.insert((&component.package_id, &descriptor.component)) {
                return Err(CatalogIdentityError::DuplicateMember {
                    field: "components",
                    id: format!("{}::{}", component.package_id, descriptor.component),
                });
            }
            if component.package_id.as_str() == wamn_package::PALETTE_PACKAGE_ID {
                if component.descriptor.operations.values().any(|operation| {
                    operation.registered_operation.is_some() || operation.host_transaction
                }) {
                    return invalid(
                        "platform palette components cannot own application operations or SQL",
                    );
                }
            } else {
                validate_package_member(&package_versions, &component.package_id)?;
            }

            if component.descriptor.operations.is_empty() && !component.descriptor.data_change {
                return invalid("a serving component must export at least one operation");
            }
            for operation in descriptor.operations.values() {
                wamn_component_policy::signed_file_reads(operation).map_err(|error| {
                    CatalogIdentityError::InvalidDefinition {
                        message: error.to_string(),
                    }
                })?;
            }
            for (export, operation) in &component.descriptor.operations {
                validate_registered_operation(
                    &package_versions,
                    &component.package_id,
                    operation.registered_operation.as_ref(),
                )?;
                if operation
                    .registered_operation
                    .as_ref()
                    .is_some_and(|registered| registered.as_str() != export.as_str())
                {
                    return invalid(format!(
                        "component export {export:?} and registered operation {:?} differ",
                        operation.registered_operation
                    ));
                }
                wamn_component_policy::validate_committed_result_schema(
                    operation.registered_operation.as_ref(),
                    operation.committed_result_schema.as_ref(),
                ).map_err(|error| CatalogIdentityError::InvalidDefinition {
                    message: format!("serving component operation {export:?} carries invalid committed-result facts: {error}"),
                })?;
            }
        }

        let mut routes = BTreeSet::new();
        for route in &self.routes {
            validate_package_member(&package_versions, &route.package_id)?;

            if route.type_ == OperationType::EventHandler {
                return invalid(format!(
                    "route {}::{} operation {:?} is an event handler, and an event handler is not a route",
                    route.package_id, route.component, route.operation
                ));
            }
            let providers = self
                .components
                .iter()
                .filter(|component| {
                    component.package_id == route.package_id
                        && component.descriptor.component == route.component
                        && component
                            .descriptor
                            .operations
                            .contains_key(&route.operation)
                })
                .count();
            if providers != 1 {
                return invalid(format!(
                    "route {}::{} operation {:?} resolves to {providers} release components",
                    route.package_id, route.component, route.operation
                ));
            }
            if !routes.insert((
                route.package_id.as_str(),
                route.component.as_str(),
                route.operation.as_str(),
            )) {
                return invalid(format!(
                    "route {}::{} operation {:?} occurs more than once",
                    route.package_id, route.component, route.operation
                ));
            }
        }

        for (attachment_id, attachment) in &self.attachments {
            validate_package_member(&package_versions, &attachment.package_id)?;
            validate_route_target(&routes, attachment_id, attachment)?;
            validate_attachment(
                &package_versions,
                attachment_id,
                &attachment.package_id,
                &attachment.definition,
                &attachment.auth_policy,
                attachment.registered_operation.as_ref(),
            )?;
        }

        Ok(())
    }
}

fn validate_format_version(document: &Value) -> Result<(), CatalogIdentityError> {
    let Some(version) = document.get("format-version") else {
        return invalid("serving manifest format-version is required");
    };
    if version.as_u64() == Some(u64::from(SERVING_MANIFEST_FORMAT_VERSION)) {
        return Ok(());
    }
    let requested = match version {
        Value::String(value) => value.clone(),
        other => other.to_string(),
    };
    Err(CatalogIdentityError::UnsupportedServingManifestVersion { requested })
}

fn validate_route_target(
    routes: &BTreeSet<(&str, &str, &str)>,
    attachment_id: &CanonicalName,
    attachment: &RouteAttachment,
) -> Result<(), CatalogIdentityError> {
    let component = attachment.component.as_str();
    let operation = attachment.operation.as_str();

    if !routes.contains(&(attachment.package_id.as_str(), component, operation)) {
        return Err(CatalogIdentityError::UnresolvableManifestRoute {
            package_id: attachment.package_id.clone(),
            component: component.to_owned(),
            operation: operation.to_owned(),
        });
    }
    if attachment
        .registered_operation
        .as_ref()
        .is_some_and(|registered| registered.as_str() != operation)
    {
        return invalid(format!(
            "attachment {attachment_id:?} registered operation {:?} differs from its route operation {operation:?}",
            attachment.registered_operation
        ));
    }
    Ok(())
}

/// The tests that every attachment passes, whatever it targets.
fn validate_attachment(
    package_versions: &BTreeMap<
        &wamn_package::PackageName,
        &wamn_package::package_version::PackageVersion,
    >,
    attachment_id: &CanonicalName,
    package_id: &wamn_package::PackageName,
    definition: &Value,
    auth_policy: &Value,
    registered_operation: Option<&wamn_package::registered_operation::RegisteredOperation>,
) -> Result<(), CatalogIdentityError> {
    if !definition.is_object() {
        return invalid("attachment definition must be a JSON object");
    }
    let policy = parse_attachment_auth_policy(auth_policy).ok_or_else(|| {
        CatalogIdentityError::InvalidAttachmentAuthPolicy {
            attachment_id: attachment_id.to_owned(),
        }
    })?;
    if policy.has_no_caller() && registered_operation.is_some() {
        return Err(CatalogIdentityError::UnauthenticatedRegisteredOperation {
            attachment_id: attachment_id.to_owned(),
        });
    }
    validate_registered_operation(package_versions, package_id, registered_operation)
}

fn validate_package_member(
    package_versions: &BTreeMap<
        &wamn_package::PackageName,
        &wamn_package::package_version::PackageVersion,
    >,
    package_id: &wamn_package::PackageName,
) -> Result<(), CatalogIdentityError> {
    if !package_versions.contains_key(package_id) {
        return Err(CatalogIdentityError::InvalidDefinition {
            message: format!("package {package_id:?} is absent from the effective release"),
        });
    }
    Ok(())
}

fn validate_registered_operation(
    package_versions: &BTreeMap<
        &wamn_package::PackageName,
        &wamn_package::package_version::PackageVersion,
    >,
    package_id: &wamn_package::PackageName,
    operation: Option<&wamn_package::registered_operation::RegisteredOperation>,
) -> Result<(), CatalogIdentityError> {
    let Some(operation) = operation else {
        return Ok(());
    };
    let package_version = package_versions
        .get(package_id)
        .expect("package membership was validated before operation identity");
    validate_canonical_operation_for_package(operation, package_id, package_version)
        .map_err(Into::into)
}

fn invalid<T>(message: impl Into<String>) -> Result<T, CatalogIdentityError> {
    Err(CatalogIdentityError::InvalidDefinition {
        message: message.into(),
    })
}

fn within_delivery_limit(bytes: usize) -> Result<(), CatalogIdentityError> {
    if bytes > MAX_SERVING_MANIFEST_BYTES {
        return Err(CatalogIdentityError::ManifestTooLarge {
            bytes,
            limit: MAX_SERVING_MANIFEST_BYTES,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wamn_package::{
        AttachmentAuthPolicy, NO_AUTHENTICATION_MODE, PAT_AUTHENTICATION_MODE,
        SESSION_AUTHENTICATION_MODE,
    };

    const COMPONENT_A: &str =
        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const COMPONENT_B: &str =
        "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const DEFINITION: &str =
        "sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

    fn release() -> ServingRelease {
        ServingRelease {
            packages: BTreeSet::from([
                PackageCoordinate::new("base".parse().unwrap(), "1.0.0".parse().unwrap()).unwrap(),
                PackageCoordinate::new("overlay".parse().unwrap(), "3.0.0".parse().unwrap())
                    .unwrap(),
            ]),
        }
    }

    fn components() -> BTreeSet<ServingComponent> {
        [
            (
                "overlay",
                "3.0.0",
                "transform",
                COMPONENT_B,
                "overlay:transform/map@3.0.0",
            ),
            (
                "base",
                "1.0.0",
                "http-request",
                COMPONENT_A,
                "base:widget/get@1.0.0",
            ),
        ]
        .into_iter()
        .map(|(package, version, component, digest, operation)| {
            let fact = AdmittedComponent {
                data_change: false,
                target: wamn_component_policy::ComponentPackageCoordinate {
                    project_env_key: "org-a--dev--project".parse().unwrap(),
                    package_id: package.parse().unwrap(),
                    package_version: version.parse().unwrap(),
                },
                component: component.parse().unwrap(),
                interface_version: "0.1".parse().unwrap(),
                operations: BTreeMap::from([(
                    operation.parse().unwrap(),
                    wamn_component_policy::AdmittedComponentOperation {
                        registered_operation: Some(operation.parse().unwrap()),
                        committed_result_schema: None,
                        host_transaction: false,
                        input_ports: Vec::new(),
                        output_ports: Vec::new(),
                        parameters: Vec::new(),
                    },
                )]),
                component_digest: digest.parse().unwrap(),
                imports: Vec::new(),
                imports_fingerprint: wamn_digest::canonical_json_sha256(&serde_json::json!([])),
                effects: Vec::new(),
            };
            ServingComponent::project(&fact, Vec::new())
        })
        .collect()
    }

    fn routes() -> BTreeSet<ServingRoute> {
        BTreeSet::from([ServingRoute {
            package_id: "base".parse().unwrap(),
            component: "http-request".parse().unwrap(),
            operation: "base:widget/get@1.0.0".parse().unwrap(),
            type_: OperationType::Get,
            reads: BTreeSet::new(),
            revision: None,
            idempotency: None,
        }])
    }

    fn route_attachment() -> ServingAttachment {
        ServingAttachment {
            target: AttachmentTarget::Route {
                component: "http-request".parse().unwrap(),
                operation: "base:widget/get@1.0.0".parse().unwrap(),
            },
            ..attachment()
        }
    }

    fn attachment() -> ServingAttachment {
        ServingAttachment {
            type_: AttachmentType::Http,
            package_id: "base".parse().unwrap(),
            target: AttachmentTarget::Route {
                component: "http-request".parse().unwrap(),
                operation: "base:widget/get@1.0.0".parse().unwrap(),
            },
            definition_hash: DEFINITION
                .parse()
                .expect("fixture definition hash is canonical"),
            definition: serde_json::json!({
                "id": "orders",
                "type": "http",
                "route": {"host": "*", "path": "/orders", "method": "POST"}
            }),
            auth_policy: serde_json::json!({"modes": ["pat"]}),
            registered_operation: Some("base:widget/get@1.0.0".parse().unwrap()),
        }
    }

    /// The document of these facts, admitted through its canonical bytes as a
    /// serving process admits its mount.
    fn admit(
        release: ServingRelease,
        components: BTreeSet<ServingComponent>,
        routes: BTreeSet<ServingRoute>,
        attachments: BTreeMap<CanonicalName, ServingAttachment>,
    ) -> Result<ServingManifest, CatalogIdentityError> {
        let document = ServingManifest {
            format_version: SERVING_MANIFEST_FORMAT_VERSION,
            release,
            components,
            routes,
            attachments: route_attachments(attachments),
            host_routes: BTreeSet::new(),
        };
        ServingManifest::from_canonical_bytes(&document.canonical_bytes())
            .map(|(manifest, _)| manifest)
    }

    fn manifest() -> ServingManifest {
        admit(
            release(),
            components(),
            routes(),
            BTreeMap::from([
                ("orders".parse().unwrap(), attachment()),
                ("widget-get".parse().unwrap(), route_attachment()),
            ]),
        )
        .expect("fixture manifest is valid")
    }

    #[test]
    fn collection_insertion_order_cannot_reach_identity() {
        let forward = manifest();
        let reversed = admit(
            release(),
            components().into_iter().rev().collect(),
            routes().into_iter().rev().collect(),
            BTreeMap::from([
                ("widget-get".parse().unwrap(), route_attachment()),
                ("orders".parse().unwrap(), attachment()),
            ]),
        )
        .expect("reordered fixture is valid");

        assert_eq!(forward.canonical_bytes(), reversed.canonical_bytes());
        assert_eq!(forward.digest(), reversed.digest());
    }

    #[test]
    fn only_canonical_manifest_bytes_are_admitted() {
        let manifest = manifest();
        let bytes = manifest.canonical_bytes();
        assert_eq!(
            ServingManifest::from_canonical_bytes(&bytes),
            Ok((manifest.clone(), manifest.digest()))
        );

        let value: Value = serde_json::from_slice(&bytes).expect("canonical bytes are JSON");
        let indented = serde_json::to_vec_pretty(&value).expect("document serializes");
        assert_eq!(
            ServingManifest::from_canonical_bytes(&indented),
            Err(CatalogIdentityError::NonCanonicalJson)
        );
    }

    #[test]
    fn unsupported_formats_return_the_requested_version() {
        for version in
            (0..SERVING_MANIFEST_FORMAT_VERSION).chain([SERVING_MANIFEST_FORMAT_VERSION + 1])
        {
            let unsupported = serde_json::to_vec(&serde_json::json!({
                "format-version": version,
                "release": {}
            }))
            .unwrap();
            let error = ServingManifest::from_canonical_bytes(&unsupported)
                .expect_err("only the current format enters the decoder");
            assert_eq!(
                error,
                CatalogIdentityError::UnsupportedServingManifestVersion {
                    requested: version.to_string()
                }
            );
        }
    }

    #[test]
    fn registered_operations_match_the_containing_package_coordinate() {
        for operation in ["overlay:widget/get@3.0.0", "base:widget/get@2.0.0"] {
            let mut mismatched = attachment();
            mismatched.registered_operation = Some(operation.parse().unwrap());
            let _error = admit(
                release(),
                components(),
                routes(),
                BTreeMap::from([("orders".parse().unwrap(), mismatched)]),
            )
            .expect_err("attachment operation must match its selected package coordinate");
        }

        let mut mismatched_components = components();
        let mut component = mismatched_components
            .pop_first()
            .expect("fixture has a component");
        let component_operation = component
            .descriptor
            .operations
            .values_mut()
            .next()
            .expect("fixture component has an operation");
        component_operation.registered_operation =
            Some("overlay:widget/get@3.0.0".parse().unwrap());
        mismatched_components.insert(component);
        let _error = admit(release(), mismatched_components, routes(), BTreeMap::new())
            .expect_err("component operation must match its selected package coordinate");
    }

    #[test]
    fn signature_policy_has_exact_fields_and_no_caller() {
        let policy = serde_json::json!({
            "modes": ["signature"], "header": "X-Signature", "credential": "webhook"
        });
        let parsed = parse_attachment_auth_policy(&policy).unwrap();
        assert_eq!(
            parsed,
            AttachmentAuthPolicy::Signature {
                header: "X-Signature",
                credential: "webhook"
            }
        );
        assert!(parsed.has_no_caller());
        assert!(!parsed.allows_pat());
        assert!(!parsed.allows_session());
        for malformed in [
            serde_json::json!({"modes":["signature"]}),
            serde_json::json!({"modes":["signature"],"header":"","credential":"webhook"}),
            serde_json::json!({"modes":["signature"],"header":"X-Signature","credential":""}),
            serde_json::json!({"modes":["signature"],"header":null,"credential":"webhook"}),
            serde_json::json!({"modes":["signature"],"header":"X-Signature","credential":1}),
            serde_json::json!({"modes":["signature"],"header":"X-Signature","credential":"webhook","extra":true}),
            serde_json::json!({"modes":["signature","pat"],"header":"X-Signature","credential":"webhook"}),
            serde_json::json!({"modes":["session","signature"],"header":"X-Signature","credential":"webhook"}),
            serde_json::json!({"modes":["none","signature"],"header":"X-Signature","credential":"webhook"}),
            serde_json::json!({"modes":["signature","signature"],"header":"X-Signature","credential":"webhook"}),
        ] {
            assert_eq!(
                parse_attachment_auth_policy(&malformed),
                None,
                "{malformed}"
            );
        }
        let mut signed = attachment();
        signed.auth_policy = policy;
        let build = |signed| {
            admit(
                release(),
                components(),
                routes(),
                BTreeMap::from([("orders".parse().unwrap(), signed)]),
            )
        };
        assert_eq!(
            build(signed.clone()),
            Err(CatalogIdentityError::UnauthenticatedRegisteredOperation {
                attachment_id: "orders".parse().unwrap(),
            })
        );
        signed.registered_operation = None;
        let manifest = build(signed).unwrap();
        let (decoded, _) =
            ServingManifest::from_canonical_bytes(&manifest.canonical_bytes()).unwrap();
        assert_eq!(decoded, manifest);
    }

    #[test]
    fn attachment_auth_policy_modes_are_closed_and_required() {
        for policy in [
            serde_json::json!(null),
            serde_json::json!({}),
            serde_json::json!({"mode": 7}),
            serde_json::json!({"mode": "invented"}),
            serde_json::json!({"mode": "pat"}),
            serde_json::json!({"modes": []}),
            serde_json::json!({"modes": "pat"}),
            serde_json::json!({"modes": ["pat", "pat"]}),
            serde_json::json!({"modes": ["none", "pat"]}),
            serde_json::json!({"modes": ["session", "pat"]}),
            serde_json::json!({"modes": ["invented"]}),
            serde_json::json!({"modes": ["pat"], "mode": "pat"}),
        ] {
            let mut malformed = attachment();
            malformed.auth_policy = policy;
            assert_eq!(
                admit(
                    release(),
                    components(),
                    routes(),
                    BTreeMap::from([("orders".parse().unwrap(), malformed)]),
                ),
                Err(CatalogIdentityError::InvalidAttachmentAuthPolicy {
                    attachment_id: "orders".parse().unwrap(),
                })
            );
        }

        for modes in [
            serde_json::json!([PAT_AUTHENTICATION_MODE]),
            serde_json::json!([SESSION_AUTHENTICATION_MODE]),
            serde_json::json!([PAT_AUTHENTICATION_MODE, SESSION_AUTHENTICATION_MODE]),
        ] {
            let mut authenticated = attachment();
            authenticated.auth_policy = serde_json::json!({"modes": modes});
            admit(
                release(),
                components(),
                routes(),
                BTreeMap::from([("orders".parse().unwrap(), authenticated)]),
            )
            .expect("authenticated modes admit a registered operation");
        }

        let mut anonymous = attachment();
        anonymous.auth_policy = serde_json::json!({"modes": [NO_AUTHENTICATION_MODE]});
        assert_eq!(
            admit(
                release(),
                components(),
                routes(),
                BTreeMap::from([("orders".parse().unwrap(), anonymous)]),
            ),
            Err(CatalogIdentityError::UnauthenticatedRegisteredOperation {
                attachment_id: "orders".parse().unwrap(),
            })
        );
    }

    #[test]
    fn one_effective_release_selects_only_one_version_of_each_package() {
        let mut duplicate = release();
        duplicate.packages.insert(
            PackageCoordinate::new("base".parse().unwrap(), "2.0.0".parse().unwrap()).unwrap(),
        );
        let error = admit(duplicate, components(), routes(), BTreeMap::new())
            .expect_err("two versions of one package must refuse");
        assert_eq!(
            error,
            CatalogIdentityError::DuplicateMember {
                field: "release-packages",
                id: "base".into(),
            }
        );
    }

    #[test]
    fn the_delivery_ceiling_is_enforced_at_the_reader() {
        let mount = vec![b'x'; MAX_SERVING_MANIFEST_BYTES + 1];
        assert_eq!(
            ServingManifest::from_canonical_bytes(&mount),
            Err(CatalogIdentityError::ManifestTooLarge {
                bytes: MAX_SERVING_MANIFEST_BYTES + 1,
                limit: MAX_SERVING_MANIFEST_BYTES,
            })
        );
    }

    #[test]
    fn an_attachment_target_is_flat_on_the_wire_and_names_exactly_one_target() {
        let route = serde_json::to_value(route_attachment()).expect("attachment serializes");
        assert_eq!(route["component"], "http-request");
        assert_eq!(route["operation"], "base:widget/get@1.0.0");
        assert!(route.get("graph-id").is_none() && route.get("graph-version").is_none());
        assert_eq!(
            serde_json::from_value::<ServingAttachment>(route.clone()).unwrap(),
            route_attachment()
        );

        let mut both = route.clone();
        both["graph-id"] = serde_json::json!("retired");
        both["graph-version"] = serde_json::json!(1);
        let mut neither = route.clone();
        neither.as_object_mut().unwrap().remove("component");
        neither.as_object_mut().unwrap().remove("operation");
        let mut half = route;
        half.as_object_mut().unwrap().remove("operation");
        for document in [both, neither, half] {
            let _error = serde_json::from_value::<ServingAttachment>(document)
                .expect_err("an attachment requires a route target");
        }
    }

    #[test]
    fn route_attachment_targets_are_exact() {
        let mut absent = route_attachment();
        absent.target = AttachmentTarget::Route {
            component: "http-request".parse().unwrap(),
            operation: "base:widget/list@1.0.0".parse().unwrap(),
        };
        absent.registered_operation = None;
        assert_eq!(
            admit(
                release(),
                components(),
                routes(),
                BTreeMap::from([("widget-get".parse().unwrap(), absent)]),
            ),
            Err(CatalogIdentityError::UnresolvableManifestRoute {
                package_id: "base".parse().unwrap(),
                component: "http-request".into(),
                operation: "base:widget/list@1.0.0".into(),
            })
        );

        let mut other_package = route_attachment();
        other_package.package_id = "overlay".parse().unwrap();
        other_package.registered_operation = None;
        assert!(matches!(
            admit(
                release(),
                components(),
                routes(),
                BTreeMap::from([("widget-get".parse().unwrap(), other_package)]),
            ),
            Err(CatalogIdentityError::UnresolvableManifestRoute { .. })
        ));

        let mut mismatched = route_attachment();
        mismatched.registered_operation = Some("base:widget/list@1.0.0".parse().unwrap());
        let _error = admit(
            release(),
            components(),
            routes(),
            BTreeMap::from([("widget-get".parse().unwrap(), mismatched)]),
        )
        .expect_err("a route attachment cannot grant another operation");
    }

    #[test]
    fn a_route_resolves_to_one_release_component_export() {
        let route = routes().pop_first().expect("fixture has a route");
        let unexported = ServingRoute {
            operation: "base:widget/list@1.0.0".parse().unwrap(),
            ..route.clone()
        };
        let handler = ServingRoute {
            type_: OperationType::EventHandler,
            ..route.clone()
        };
        let duplicate = BTreeSet::from([
            route.clone(),
            ServingRoute {
                type_: OperationType::Query,
                ..route
            },
        ]);
        for routes in [
            BTreeSet::from([unexported]),
            BTreeSet::from([handler]),
            duplicate,
        ] {
            let _error = admit(release(), components(), routes, BTreeMap::new())
                .expect_err("an inexact route must refuse");
        }
    }
}
