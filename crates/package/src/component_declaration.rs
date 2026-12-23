//! Authored component declarations.

use crate::{PackageCoordinate, canonical_name::CanonicalName};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// One author-declared input or output port before admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ComponentPortDeclaration {
    pub name: CanonicalName,
    pub schema: Value,
}

/// One author-declared component parameter before admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ComponentParameterDeclaration {
    pub name: CanonicalName,
    pub schema: Value,
    pub required: bool,
}

/// The closed set of connection types an admitted component may require.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComponentConnectionType {
    Http,
    Device,
    Blobstore,
}

const HOST_CONNECTION_INTERFACES: [(&str, ComponentConnectionType); 5] = [
    ("wamn:connection/http@0.1.0", ComponentConnectionType::Http),
    ("wamn:device/bytes@0.1.0", ComponentConnectionType::Device),
    (
        "wasmcloud:blobstore/blobstore@0.1.0",
        ComponentConnectionType::Blobstore,
    ),
    (
        "wasmcloud:blobstore/container@0.1.0",
        ComponentConnectionType::Blobstore,
    ),
    (
        "wasmcloud:blobstore/types@0.1.0",
        ComponentConnectionType::Blobstore,
    ),
];

impl ComponentConnectionType {
    /// Match an exact host interface identity.
    pub fn from_import(interface: &str) -> Option<Self> {
        HOST_CONNECTION_INTERFACES
            .iter()
            .find_map(|&(name, type_)| (name == interface).then_some(type_))
    }

    /// Whether a WIT package supplies a host connection.
    pub fn is_import_package(package: &str) -> bool {
        HOST_CONNECTION_INTERFACES
            .iter()
            .any(|&(interface, _)| split_interface_at(interface, b'/').0 == package)
    }

    /// Full WIT interface identities that the host supplies for this connection.
    pub fn interfaces(self) -> impl Iterator<Item = &'static str> {
        HOST_CONNECTION_INTERFACES
            .into_iter()
            .filter_map(move |(interface, type_)| (type_ == self).then_some(interface))
    }

    /// Exact WIT package whose import this connection type needs.
    pub const fn import_package(self) -> &'static str {
        self.import_package_version().0
    }

    /// Exact WIT package and version whose import this connection type needs.
    pub const fn import_package_version(self) -> (&'static str, &'static str) {
        let mut index = 0;
        while index < HOST_CONNECTION_INTERFACES.len() {
            let (interface, type_) = HOST_CONNECTION_INTERFACES[index];
            if type_ as u8 == self as u8 {
                let (package, interface) = split_interface_at(interface, b'/');
                let (_, version) = split_interface_at(interface, b'@');
                return (package, version);
            }
            index += 1;
        }
        panic!("each host connection type needs a WIT interface");
    }
}

const fn split_interface_at(interface: &str, separator: u8) -> (&str, &str) {
    let mut index = 0;
    while index < interface.len() {
        if interface.as_bytes()[index] == separator {
            let (left, rest) = interface.split_at(index);
            return (left, rest.split_at(1).1);
        }
        index += 1;
    }
    panic!("host connection interfaces need a package, interface and version");
}

/// The source of a connection name: a declared alias or a node parameter.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ComponentConnectionAlias {
    Name(CanonicalName),
    Configuration { parameter: CanonicalName },
}

impl From<CanonicalName> for ComponentConnectionAlias {
    fn from(name: CanonicalName) -> Self {
        Self::Name(name)
    }
}
impl ComponentConnectionAlias {
    /// The static alias, when the declaration does not read node configuration.
    pub fn name(&self) -> Option<&CanonicalName> {
        match self {
            Self::Name(name) => Some(name),
            Self::Configuration { .. } => None,
        }
    }
    /// Resolve a declaration against the host-owned node configuration.
    pub fn resolve(&self, configuration: &BTreeMap<CanonicalName, Value>) -> Option<CanonicalName> {
        match self {
            Self::Name(name) => Some(name.clone()),
            Self::Configuration { parameter } => configuration
                .get(parameter)?
                .as_str()
                .and_then(|name| name.parse().ok()),
        }
    }
    /// Whether an application alias can supply this declaration's binding.
    pub fn accepts(&self, name: &CanonicalName) -> bool {
        match self {
            Self::Name(declared) => declared == name,
            Self::Configuration { .. } => true,
        }
    }
}

/// The operations a published connection permits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectionMode {
    Read,
    Write,
    /// Modes of configured palette aliases, indexed by package and alias.
    ByBinding(BTreeMap<crate::PackageName, BTreeMap<CanonicalName, ConnectionMode>>),
}
impl ConnectionMode {
    /// Read the sealed mode of one concrete binding. Nested maps are refused.
    pub fn read_only(&self, package: &crate::PackageName, alias: &CanonicalName) -> Option<bool> {
        let mode = match self {
            Self::ByBinding(packages) => packages.get(package)?.get(alias)?,
            mode => mode,
        };
        match mode {
            Self::Read => Some(true),
            Self::Write => Some(false),
            Self::ByBinding(_) => None,
        }
    }
}

/// One portable connection the component reaches under an author-chosen alias.
///
/// The alias is the author-owned half: it is the `requirement` string the guest
/// names at the connection boundary, and the coordinate an environment
/// binds to a concrete instance. Connection SEMANTICS are platform-owned and
/// selected whole by `requirement-type`, never authored field by field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ComponentConnection {
    pub mode: ConnectionMode,
    pub store_alias: ComponentConnectionAlias,
    pub requirement_type: ComponentConnectionType,
}

/// One operation exported by component bytes before admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ComponentOperationDeclaration {
    /// Explicit application permission identity. Palette operations carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_operation: Option<crate::registered_operation::RegisteredOperation>,
    /// A matching successful payload shows that this registered command committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_result_schema: Option<Value>,
    pub input_ports: Vec<ComponentPortDeclaration>,
    pub output_ports: Vec<ComponentPortDeclaration>,
    pub parameters: Vec<ComponentParameterDeclaration>,
}

/// Component-owned facts presented with exact component bytes for admission.
///
/// Each map key is the exact exported `wamn:node/handler` instance name. A
/// package operation repeats that key in `registered-operation`; palette
/// operations leave the authorization identity absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ComponentDeclaration<T = PackageCoordinate> {
    pub target: T,
    pub component: CanonicalName,
    pub interface_version: CanonicalName,
    pub operations: BTreeMap<CanonicalName, ComponentOperationDeclaration>,
    /// Allow calls to devices permitted for this application.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edge_connections: bool,
    /// External connections available to every operation of this component.
    #[serde(default)]
    pub connections: Vec<ComponentConnection>,
}
