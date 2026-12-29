//! Strict package declarations and operation vocabulary.

use std::collections::{BTreeMap, BTreeSet};

use crate::record_history::{
    HISTORY_TABLE_SUFFIX, NO_LOG_RETENTION, history_object_names_fit, is_history_table_name,
    is_log_retention,
};
use serde::{Deserialize, Serialize};

pub mod authored;
pub mod deploy;
mod manifest_error;
pub mod source_name;

use self::source_name::SourceName;
use crate::canonical_name::CanonicalName;
use crate::local_operation::LocalOperation;
use crate::schema::FilterMatch;
use crate::{OperationType, RouteAuthModes};
pub use manifest_error::{ManifestError, ManifestErrorType};

/// Accepted request element count for the public envelope.
pub const ENVELOPE: CountLimitDeclaration = CountLimitDeclaration {
    minimum: 1,
    maximum: 100,
    label: None,
    description: None,
};

/// Default raw request body limit in bytes.
pub const RAW_BODY_MAXIMUM: u32 = 1_048_576;

/// Request field that carries the caller's idempotency key.
pub const IDEMPOTENCY_KEY_FIELD: &str = "idempotency_key";

/// Whether a request path names the idempotency key.
pub fn is_idempotency_key_path(path: &str) -> bool {
    path.strip_prefix("value.").unwrap_or(path) == IDEMPOTENCY_KEY_FIELD
}

/// The control-owned table that maps relation OIDs to package entities.
pub const ENTITY_TABLE: &str = "wamn_entity";

/// The control-owned table that records relations excluded from CDC.
pub const CDC_EXCLUSION_TABLE: &str = "wamn_cdc_exclusion";

pub const CONTROL_OWNED_RELATION_TABLES: [&str; 2] = [ENTITY_TABLE, CDC_EXCLUSION_TABLE];

macro_rules! package_manifests {
    ($($(#[$attribute:meta])* $field:ident: $type:ty,)*) => {
        /// Package declarations and build facts from compiled `wamn.json`.
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields, bound(deserialize = "D: Deserialize<'de>"))]
        pub struct PackageManifest<D> {
            $($(#[$attribute])* pub $field: $type,)*
            #[serde(default)]
            pub custom_operations: BTreeMap<LocalOperation, CustomOperationDeclaration>,
            /// Build facts. Authored documents cannot state this member.
            #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
            pub compiled_operations: BTreeMap<LocalOperation, crate::OperationDescription>,
            /// Deployment facts written by the build and completed at publication.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub deploy: Option<deploy::CompiledDeploy<D>>,
        }

        /// Package declarations before the build adds WIT and PostgreSQL facts.
        #[derive(Debug, Clone, Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        pub struct AuthoredManifest {
            $($(#[$attribute])* pub $field: $type,)*
            #[serde(default)]
            pub custom_operations: BTreeMap<LocalOperation, authored::AuthoredOperation>,
        }

        impl AuthoredManifest {
            fn with_described_operations<D>(
                self,
                custom_operations: BTreeMap<LocalOperation, CustomOperationDeclaration>,
            ) -> PackageManifest<D> {
                PackageManifest {
                    $($field: self.$field,)*
                    custom_operations,
                    compiled_operations: BTreeMap::new(),
                    deploy: None,
                }
            }
        }
    };
}

package_manifests! {
    package: PackageIdentity,
    /// The package name the generated TypeScript client carries.
    ///
    /// A package that omits it generates no TypeScript at all. Nothing is
    /// published to a registry: the name is what a workspace imports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_package: Option<ClientPackage>,
    #[serde(default)]
    base_dependencies: BTreeMap<SourceName, BaseDependencyRequirement>,
    /// The target types the package may run on. Empty reads as `cloud` only,
    /// and a package with models runs on `cloud` only
    /// (docs/architecture/data-access.md#declaration).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    targets: Vec<Target>,
    /// The number sequences the package fills or calls, by name, each with
    /// its default pattern.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    sequences: BTreeMap<SourceName, SequenceDeclaration>,
    models: BTreeMap<SourceName, ModelDeclaration>,
    #[serde(default)]
    internal_relations: BTreeMap<SourceName, InternalRelationDeclaration>,
    connections: BTreeMap<crate::canonical_name::CanonicalName, ConnectionDeclaration>,
    components: BTreeMap<SourceName, ComponentDeclaration>,
    /// The route entries generation writes for the generated operations.
    #[serde(default, skip_serializing_if = "RoutesDeclaration::is_default")]
    routes: RoutesDeclaration,
}

/// An external connection required by a package, without deployment values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionDeclaration {
    pub interface: String,
    pub mode: ConnectionMode,
}

/// Whether a declared connection name is a WIT label of at most 63 bytes.
pub fn valid_wit_connection_label(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Whether the host selects the connection by name at run time.
pub fn host_connection_interface(interface: &str) -> bool {
    crate::ComponentConnectionType::from_import(interface).is_some()
}

/// The operations that a connection binding permits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionMode {
    Read,
    Write,
}

impl From<ConnectionMode> for crate::ConnectionMode {
    fn from(mode: ConnectionMode) -> Self {
        match mode {
            ConnectionMode::Read => Self::Read,
            ConnectionMode::Write => Self::Write,
        }
    }
}

/// One strict package-local operation backed only by declared static SQL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomOperationDeclaration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topics: Option<Vec<crate::event_topic::EventTopic>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<wamn_role::RoleName>,
    /// Whether this authored read supports changes. Omitted means disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<bool>,
    /// Validated catalog facts for an authored read that supports changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes_source: Option<crate::changes::ChangesSource>,
    /// Whether this read's screen follows its changes through the sync store.
    /// Omitted means disabled. Only a read with changes can declare it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<bool>,
    #[serde(
        rename = "type",
        deserialize_with = "deserialize_custom_operation_type"
    )]
    pub type_: OperationType,
    pub visibility: OperationVisibility,
    #[serde(default)]
    pub permission: Option<LocalOperation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<SourceName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<SourceName>,
    pub input: CustomOperationInputDeclaration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<CustomOperationResultDeclaration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<SourceName>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub error_details: BTreeMap<SourceName, OperationErrorDetailDeclaration>,
    #[serde(default)]
    pub constraint_errors: BTreeMap<SourceName, SourceName>,
    #[serde(default)]
    pub relations: Vec<StaticSqlRelationDeclaration>,
    #[serde(default)]
    pub statements: BTreeMap<SourceName, StaticSqlStatementDeclaration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction: Option<CommandTransaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automatic_retry: Option<bool>,
    /// How this command survives a repeat. Required for a command and refused
    /// for every other type. Nothing about it is inferred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_by: Option<CommandIdempotence>,
    /// Authored screen text for the operation itself. A component exports the
    /// label, and the page that places the component decides where it goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What this read lists. Every read that a table shows states it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lists: Option<ListDeclaration>,
}

fn deserialize_custom_operation_type<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<OperationType, D::Error> {
    const TYPES: [OperationType; 4] = [
        OperationType::Projection,
        OperationType::Command,
        OperationType::EventHandler,
        OperationType::ScreenTopic,
    ];
    const NAMES: &[&str] = &[
        TYPES[0].as_str(),
        TYPES[1].as_str(),
        TYPES[2].as_str(),
        TYPES[3].as_str(),
    ];
    let value = String::deserialize(deserializer)?;
    TYPES
        .into_iter()
        .find(|type_| type_.as_str() == value)
        .ok_or_else(|| serde::de::Error::unknown_variant(&value, NAMES))
}

impl CustomOperationDeclaration {
    /// Route visibility declared for this operation.
    pub const fn visibility(&self) -> OperationVisibility {
        self.visibility
    }

    /// Exact public permission, absent for a private operation.
    pub fn permission(&self) -> Option<&LocalOperation> {
        self.permission.as_ref()
    }

    /// Optional package-local component group; omission selects the sole group.
    pub fn component(&self) -> Option<&SourceName> {
        self.component.as_ref()
    }

    /// Whether the host starts a transaction for this command or event handler.
    pub fn begins_host_transaction(&self) -> bool {
        self.transaction == Some(CommandTransaction::ExplicitPerInput)
    }

    fn declares_local_sql(&self) -> bool {
        self.connection.is_some() || !self.relations.is_empty() || !self.statements.is_empty()
    }

    /// Whether this operation declares no connection, relations, statements or host
    /// transaction.
    fn declares_no_sql(&self) -> bool {
        !self.declares_local_sql() && !self.begins_host_transaction()
    }

    /// Whether this command claims its key in the write log.
    pub const fn claims(&self) -> bool {
        matches!(self.idempotent_by, Some(CommandIdempotence::Claim))
    }

    /// The input field of the key a claim command claims in the write log:
    /// `idempotency_key`, or `value.idempotency_key` under a request element value.
    /// `None` for an operation that does not claim.
    pub fn idempotency_key_field(&self) -> Option<&str> {
        if !self.claims() {
            return None;
        }
        self.input
            .fields
            .iter()
            .find(|field| {
                is_idempotency_key_path(&field.path)
                    && field.ty == wamn_scalar::SqlValueType::Text
                    && !field.nullable
            })
            .map(|field| field.path.as_str())
    }
}

/// Transaction boundary for commands and event handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandTransaction {
    ExplicitPerInput,
}

/// How one command survives a repeat, in exactly three declared shapes.
///
/// Every command declares how it handles a repeated request.
///
/// `Claim` claims the idempotency key in the write log, so a repeat answers the stored
/// result (docs/architecture/data-access.md#the-write-log). `State` creates no identity
/// and names the row versions that guard it, so a repeat after success sees a version
/// moved and gets a typed conflict. `Stateless` declares no connection, relation or
/// statement, so it writes no state that a repeat could change. The engine's per
/// request element intent is its replay guard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandIdempotence {
    Claim,
    Stateless,
    State(StateGuardDeclaration),
}

/// The row versions that make one command idempotent by state.
///
/// The guard is named, never inferred from a field spelling. A command guarding
/// two rows with one input field passes an inferred test and emits a test that
/// cannot say which row it protects. That is a test asserting less than it
/// appears to.
///
/// `guards` maps each guarded relation to the input field carrying the caller's
/// expected version for it. One version field per relation, by construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateGuardDeclaration {
    /// Guarded relation to the input field carrying its expected version.
    pub guards: BTreeMap<String, String>,
}

/// Typed custom-operation input, with optional command-envelope bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomOperationInputDeclaration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_body_maximum: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope: Option<CountLimitDeclaration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<CountLimitDeclaration>,
    pub fields: Vec<ContractFieldDeclaration>,
}

/// One explicit count bound whose refusal stays at the operation layer.
///
/// The `line` bound owns the repeated group of a command input, which is the
/// only node of a form that no field object declares, so it also carries that
/// group's text. The `envelope` bound has no screen, and generation refuses
/// text on it rather than accepting a member nothing reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CountLimitDeclaration {
    pub minimum: u32,
    pub maximum: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Whether a field is a revision, and the input whose record it guards.
///
/// A contract spells a revision `"revision": true`, or `"revision": "<path>"`
/// when it names the input whose record it guards. A command that takes two
/// records of one model cannot say which one a revision belongs to by its
/// path, so the revision states it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Revision {
    /// `false` for a field that is no revision, `true` for one that names no input.
    Flag(bool),
    /// The path of the input whose record this revision guards.
    Guards(String),
}

impl Default for Revision {
    fn default() -> Self {
        Self::Flag(false)
    }
}

impl Revision {
    /// Whether the field is a revision.
    pub fn is_revision(&self) -> bool {
        !self.is_absent()
    }

    /// Whether the field is no revision, which the contract leaves unstated.
    pub fn is_absent(&self) -> bool {
        *self == Self::Flag(false)
    }

    /// The input whose record this revision guards, when it names one.
    pub fn guards(&self) -> Option<&str> {
        match self {
            Self::Guards(path) => Some(path),
            Self::Flag(_) => None,
        }
    }
}

/// One typed leaf in an input or result contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContractFieldDeclaration {
    pub path: String,
    #[serde(rename = "type")]
    pub ty: wamn_scalar::SqlValueType,
    pub nullable: bool,
    #[serde(default, skip_serializing_if = "Revision::is_absent")]
    pub revision: Revision,
    #[serde(default)]
    pub values: Vec<String>,
    /// Authored screen text. Separate fields let serde reject unknown keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The record this input names, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub references: Option<FieldReference>,
}

/// The model whose record one input names.
///
/// An authored operation declares this, because it has no column to read it
/// from. A generated action derives the same fact from its column's foreign
/// key, so an author writes nothing there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldReference {
    /// Model whose record the value names.
    pub model: SourceName,
    /// Input path of the same operation that narrows the list, when one does.
    ///
    /// One line of a batch names a record of the maker the operator already
    /// chose, so the line list reads that maker and nothing else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narrowed_by: Option<String>,
}

/// What one authored read operation lists: the key of each row, and the model
/// whose records the rows are, so a selector can offer them.
///
/// Every read that a table shows states it. Generation writes the same member
/// for a generated `query`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListDeclaration {
    /// Model whose records a selector offers from these rows. Absent when no
    /// selector offers them, for example rows of a total or of a history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<SourceName>,
    /// Result fields of this operation whose values together name one row.
    /// One field is spelled as a string, and several as a list.
    #[serde(with = "row_key")]
    pub key_field: Vec<String>,
    /// Result field that labels the record in the interface.
    ///
    /// If absent, clients show the declared record key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_field: Option<String>,
}

/// The spelling of a row key: one field as a string, several as a list.
pub mod row_key {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Spelling {
        One(String),
        Many(Vec<String>),
    }

    pub fn serialize<S: Serializer>(fields: &[String], serializer: S) -> Result<S::Ok, S::Error> {
        match fields {
            [field] => field.serialize(serializer),
            fields => fields.serialize(serializer),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<String>, D::Error> {
        Ok(match Spelling::deserialize(deserializer)? {
            Spelling::One(field) => vec![field],
            Spelling::Many(fields) => fields,
        })
    }
}

/// Authored field text for generated screens.
///
/// This text is for display. It leaves paths, wire names, and generated
/// identifiers unchanged. Serialization omits absent fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldText {
    /// Authored field title for OpenAPI. When absent, OpenAPI uses the field
    /// name with spaces in place of underscores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Authored field description for OpenAPI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl FieldText {
    /// Whether the author omitted every member.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.label.is_none() && self.description.is_none()
    }
}

/// Typed custom-operation result contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomOperationResultDeclaration {
    pub class: ResultClass,
    pub fields: Vec<ContractFieldDeclaration>,
    /// Result fields that the host replaces with signed file read URLs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub signed_reads: BTreeMap<String, crate::SignedFileRead>,
}

macro_rules! operation_error_literals {
    (
        $(#[$enum_attribute:meta])*
        pub enum $name:ident {
            $($(#[$variant_attribute:meta])* $variant:ident => $literal:literal,)+
        }
    ) => {
        $(#[$enum_attribute])*
        #[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
        pub enum $name {
            $(
                $(#[$variant_attribute])*
                #[serde(rename = $literal)]
                $variant,
            )+
        }

        impl $name {
            /// The literal used in the package contract.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $literal,)+
                }
            }
        }
    };
}

operation_error_literals! {
    /// Closed operation-error detail keys serialized on per request element refusals.
    pub enum OperationErrorDetailKey {
        Field => "field",
        Id => "id",
        ExpectedRowVersion => "expected_row_version",
        ObservedRowVersion => "observed_row_version",
        Minimum => "minimum",
        Maximum => "maximum",
        Observed => "observed",
        Body => "body",
        Constraint => "constraint",
        Operation => "operation",
    }
}

/// Required and optional keys for one exact error code, and the text a screen
/// shows for it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OperationErrorDetailDeclaration {
    #[serde(default)]
    pub required: Vec<OperationErrorDetailKey>,
    #[serde(default)]
    pub optional: Vec<OperationErrorDetailKey>,
    /// Authored text that a screen shows in place of the code's words, like a
    /// field label. Only an operation's own business codes have an entry here,
    /// so a platform code keeps its platform sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

operation_error_literals! {
    /// Closed generated-operation refusal vocabulary.
    pub enum AccessOperationErrorLiteral {
        InvalidInput => "invalid_input",
        NotFound => "not_found",
        ConcurrencyConflict => "concurrency_conflict",
        IdempotencyConflict => "idempotency_conflict",
        UniqueViolation => "unique_violation",
        ForeignKeyViolation => "foreign_key_violation",
        CheckViolation => "check_violation",
        ExclusionViolation => "exclusion_violation",
        Retry => "retry",
        Timeout => "timeout",
        PermissionDenied => "permission_denied",
        InternalError => "internal_error",
        /// The changes read no longer holds the history a cursor starts from.
        CursorExpired => "cursor_expired",
    }
}

impl AccessOperationErrorLiteral {
    fn from_literal(literal: &str) -> Option<Self> {
        Self::deserialize(
            serde::de::value::StrDeserializer::<serde::de::value::Error>::new(literal),
        )
        .ok()
    }

    const fn is_reserved(self) -> bool {
        !matches!(
            self,
            Self::UniqueViolation
                | Self::ForeignKeyViolation
                | Self::CheckViolation
                | Self::ExclusionViolation
        )
    }
}

/// One relation consumed by static custom-operation SQL.
/// Authored declarations use SourceName. Generated SQL facts use CanonicalName.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(bound(deserialize = "Name: Deserialize<'de>"))]
pub struct StaticSqlRelationDeclaration<Name = SourceName> {
    pub schema: Name,
    pub table: Name,
    pub insert: bool,
    #[serde(default)]
    pub constraints: Vec<Name>,
}

impl From<StaticSqlRelationDeclaration> for StaticSqlRelationDeclaration<CanonicalName> {
    fn from(relation: StaticSqlRelationDeclaration) -> Self {
        Self {
            schema: relation.schema.into(),
            table: relation.table.into(),
            insert: relation.insert,
            constraints: relation.constraints.into_iter().map(Into::into).collect(),
        }
    }
}

/// One static SQL accessor signature shared by native and Wamn projections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticSqlStatementDeclaration {
    pub path: String,
    pub fetch: StaticSqlFetch,
    #[serde(default)]
    pub parameters: Vec<StaticSqlValueDeclaration>,
    pub row: Vec<StaticSqlValueDeclaration>,
}

/// One named SQL parameter or result member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticSqlValueDeclaration {
    pub name: SourceName,
    #[serde(rename = "type")]
    pub ty: wamn_scalar::SqlValueType,
    /// `wamn build` states it for every value. A compiled `wamn.k` that does
    /// not state it reads as not null, because only the build derives it.
    #[serde(default)]
    pub nullable: bool,
}

/// Static SQL result cardinality used by generated accessors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaticSqlFetch {
    One,
    OptionalOne,
    BoundedList,
}

impl<D> PackageManifest<D> {
    /// The local names of the operations whose request element transaction the host
    /// begins: generated writes, commands and handlers that declare a transaction.
    pub fn host_transaction_operations(&self) -> Result<BTreeSet<LocalOperation>, ManifestError> {
        self.models
            .iter()
            .flat_map(|(model, declaration)| {
                declaration
                    .operations
                    .keys()
                    .filter(|action| action.changes_records())
                    .map(move |action| {
                        LocalOperation::try_from(format!("{model}.{}", action.as_str()))
                    })
            })
            .chain(
                self.custom_operations
                    .iter()
                    .filter(|(_, operation)| operation.begins_host_transaction())
                    .map(|(name, _)| Ok(name.clone())),
            )
            .collect::<Result<_, _>>()
            .map_err(ManifestError::from)
    }

    /// Decode a compiled document. Authored input is checked by `from_authored_slice`.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, ManifestError>
    where
        D: serde::de::DeserializeOwned,
    {
        let manifest = serde_json::from_slice(bytes).map_err(|source| {
            ManifestError::with_source(
                ManifestErrorType::InvalidManifest,
                "document does not match the closed manifest vocabulary",
                source,
            )
        })?;
        Ok(manifest)
    }

    /// Decode authored input before defaults erase derived-member presence.
    pub fn parse_authored(bytes: &[u8]) -> Result<Self, ManifestError>
    where
        D: serde::de::DeserializeOwned,
    {
        let decode = |source| {
            ManifestError::with_source(
                ManifestErrorType::InvalidManifest,
                "document does not match the closed manifest vocabulary",
                source,
            )
        };
        let document: serde_json::Value = serde_json::from_slice(bytes).map_err(decode)?;
        Self::refuse_derived_members(&document)?;
        serde_json::from_value(document).map_err(decode)
    }

    /// Decode and validate an authored document once at the compiler boundary.
    pub fn from_authored_slice(bytes: &[u8]) -> Result<Self, ManifestError>
    where
        D: serde::de::DeserializeOwned,
    {
        let manifest = Self::parse_authored(bytes)?;
        manifest.refuse_authored_stamps()?;
        manifest.validate()?;
        Ok(manifest)
    }

    fn refuse_derived_members(document: &serde_json::Value) -> Result<(), ManifestError> {
        for name in ["compiled_operations", "deploy"] {
            if document.get(name).is_none() {
                continue;
            }
            return Err(ManifestError::new(
                ManifestErrorType::InvalidManifest,
                format!("{name} is a compiler-owned member"),
            ));
        }

        if let Some(operations) = document
            .get("custom_operations")
            .and_then(serde_json::Value::as_object)
        {
            for (name, operation) in operations {
                for member in ["relations", "changes_source"] {
                    if operation.get(member).is_some() {
                        return Err(ManifestError::new(
                            ManifestErrorType::InvalidOperation,
                            format!("{name} states {member}, which the compiler derives"),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn refuse_authored_stamps(&self) -> Result<(), ManifestError> {
        for (name, model) in &self.models {
            if model.server_owned_fields.iter().any(|field| {
                RecordHistoryColumn::ALL
                    .iter()
                    .any(|column| column.as_str() == field)
            }) {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidModel,
                    format!(
                        "{name} states a stamp column as server-owned; the compiler derives it"
                    ),
                ));
            }
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ManifestError> {
        let manifest = self;
        for (name, connection) in &manifest.connections {
            if !valid_wit_connection_label(name.as_str()) {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidConnection,
                    "connection name must match ^[a-z][a-z0-9-]{0,62}$",
                ));
            }
            if !matches!(
                wit_parser::parse_use_path(&connection.interface),
                Ok(wit_parser::ParsedUsePath::Package(_, _))
            ) {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidConnection,
                    "connection interface must be a WIT interface identity",
                ));
            }
            if name == "postgres" {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidConnection,
                    "postgres is a host service, not a connection binding",
                ));
            }
        }

        validate_operation_vocabulary(manifest)?;
        if manifest.models.is_empty()
            && !manifest.declares_no_sql()
            && !manifest.uses_only_base_sql()
        {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidManifest,
                "manifest must declare at least one model for local SQL or a host transaction without a base",
            ));
        }

        for (name, operation) in &manifest.custom_operations {
            validate_count_text(name, operation)?;
            validate_lists(manifest, name, operation)?;
        }
        Ok(())
    }

    /// Resolve the host connections declared by one component.
    pub fn component_connections(
        &self,
        component: &SourceName,
    ) -> Result<Vec<crate::ComponentConnection>, ManifestError> {
        self.components[component]
            .connections
            .iter()
            .filter_map(|name| {
                let Some(declaration) = self.connections.get(name) else {
                    return Some(Err(ManifestError::new(
                        ManifestErrorType::InvalidConnection,
                        format!("component {component} declares unknown connection {name}"),
                    )));
                };
                let requirement_type =
                    crate::ComponentConnectionType::from_import(&declaration.interface)?;
                Some(Ok(crate::ComponentConnection {
                    store_alias: name.clone().into(),
                    requirement_type,
                    mode: declaration.mode.into(),
                }))
            })
            .collect()
    }

    /// Whether the package declares no SQL, owned relations or base dependencies.
    /// Commands can be stateless or use external claims. Event handlers declare
    /// no idempotence. Screen topics have no SQL. The package needs no application schema.
    pub fn declares_no_sql(&self) -> bool {
        self.models.is_empty()
            && self.internal_relations.is_empty()
            && self.base_dependencies.is_empty()
            && self.custom_operations.values().all(|operation| {
                (operation.type_.subscribes()
                    || matches!(
                        operation.idempotent_by,
                        Some(CommandIdempotence::Stateless | CommandIdempotence::Claim)
                    ))
                    && operation.declares_no_sql()
            })
    }

    /// Whether every SQL operation belongs to a base. The package declares only
    /// stateless commands without statements and subscriptions without SQL.
    /// Such a composition owns no application schema.
    pub fn uses_only_base_sql(&self) -> bool {
        !self.base_dependencies.is_empty()
            && self.models.is_empty()
            && self.internal_relations.is_empty()
            && self.custom_operations.values().all(|operation| {
                !operation.declares_local_sql()
                    && (operation.type_.subscribes()
                        || operation.idempotent_by == Some(CommandIdempotence::Stateless))
            })
    }
}

/// Validate and return the manifest's exact package-local operation vocabulary.
///
/// This is the shared semantic authority for generation and production grant
/// reconciliation. The package and local operation identities obey the naming
/// rule, every operation names itself as its permission token, and every
/// operation except a screen topic belongs to exactly one component artifact. A sole
/// component is the implicit package default; multi-component manifests name
/// every membership explicitly. Empty, unknown, unused, or requirement-
/// identical component groups refuse.
pub fn validate_operation_vocabulary(
    manifest: &PackageManifest<impl Sized>,
) -> Result<BTreeSet<LocalOperation>, ManifestError> {
    validate_base_dependencies(manifest)?;
    validate_internal_relation_vocabulary(manifest)?;
    validate_routes(&manifest.routes)?;

    let mut declared = BTreeSet::new();
    let mut component_by_operation = BTreeMap::new();
    let mut artifact_owners = BTreeMap::new();
    for (model_name, model) in &manifest.models {
        validate_audit_log(manifest, model_name, model)?;
        validate_delete_mode(manifest, model_name, model)?;
        if model.cdc.is_some() && model.owner != manifest.package.id {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidModel,
                format!(
                    "only the relation owner {} can exclude {model_name} from CDC",
                    model.owner
                ),
            ));
        }
        artifact_owners.insert(model_name.to_string(), format!("model {model_name}"));
        for (action, operation) in &model.operations {
            let identity = LocalOperation::try_from(format!("{model_name}.{}", action.as_str()))?;
            if operation.permission != identity {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidOperation,
                    format!(
                        "{identity} permission must equal its package-local operation identity"
                    ),
                ));
            }
            if !declared.insert(identity.clone()) {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidOperation,
                    format!("manifest repeats declared operation {identity}"),
                ));
            }
            component_by_operation.insert(identity, operation.component.as_ref());
        }
    }
    for (operation_name, operation) in &manifest.custom_operations {
        validate_custom_operation(manifest, operation_name, operation)?;
        if !declared.insert(operation_name.clone()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!("manifest repeats declared operation {operation_name}"),
            ));
        }
        if operation.type_ == OperationType::ScreenTopic {
            continue;
        }
        let artifact = custom_artifact_stem(operation_name);
        if let Some(existing) = artifact_owners.insert(
            artifact.clone(),
            format!("custom operation {operation_name}"),
        ) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{existing} and custom operation {operation_name} collide at generated/wamn/{artifact}.rs"
                ),
            ));
        }
        component_by_operation.insert(operation_name.clone(), operation.component());
    }

    validate_component_groups(manifest, &component_by_operation)?;
    Ok(declared)
}

/// Refuse a record-history declaration whose shape is invalid without a catalog.
fn validate_audit_log(
    manifest: &PackageManifest<impl Sized>,
    model_name: &crate::manifest::source_name::SourceName,
    model: &ModelDeclaration,
) -> Result<(), ManifestError> {
    let refuse =
        |message: String| Err(ManifestError::new(ManifestErrorType::InvalidModel, message));
    let Some(audit_log) = &model.audit_log else {
        if model.owner == manifest.package.id {
            return refuse(format!(
                "{model_name} owns its relation and must declare audit_log"
            ));
        }
        return Ok(());
    };
    if model.owner != manifest.package.id {
        return refuse(format!(
            "{model_name} overlays a {} relation and must not declare audit_log",
            model.owner
        ));
    }
    let selected = audit_log.columns.iter().copied().collect::<BTreeSet<_>>();
    if selected.len() != audit_log.columns.len() {
        return refuse(format!("{model_name} audit_log repeats a column"));
    }
    for (actor, time) in [
        (
            RecordHistoryColumn::CreatedBy,
            RecordHistoryColumn::CreatedAt,
        ),
        (
            RecordHistoryColumn::UpdatedBy,
            RecordHistoryColumn::UpdatedAt,
        ),
    ] {
        if selected.contains(&actor) && !selected.contains(&time) {
            return refuse(format!(
                "{model_name} audit_log selects {} without {}",
                actor.as_str(),
                time.as_str()
            ));
        }
    }
    if audit_log.retention != NO_LOG_RETENTION && !is_log_retention(&audit_log.retention) {
        return refuse(format!(
            "{model_name} audit_log retention must be none, unlimited, or P<n>D with a positive whole number of days"
        ));
    }
    if model.log_retention().is_some() && !history_object_names_fit(model.table.as_str()) {
        return Err(ManifestError::for_object(
            ManifestErrorType::InvalidModel,
            format!(
                "{model_name} logs {}.{}, and a history object name of that relation has 64 bytes or more",
                model.schema, model.table
            ),
            format!("{}.{}", model.schema, model.table),
        ));
    }
    Ok(())
}

/// Refuse a delete declaration whose shape is invalid without a catalog.
///
/// A delete action needs its mode. The mode says how rows leave the model,
/// and a model can declare it with no delete action, when only its command
/// SQL deletes rows. Only the relation owner declares either one. An overlay
/// package cannot delete a base row.
fn validate_delete_mode(
    manifest: &PackageManifest<impl Sized>,
    model_name: &crate::manifest::source_name::SourceName,
    model: &ModelDeclaration,
) -> Result<(), ManifestError> {
    let refuse =
        |message: String| Err(ManifestError::new(ManifestErrorType::InvalidModel, message));
    let declares_delete = model.operations.contains_key(&CrudAction::Delete);
    if model.owner != manifest.package.id {
        if model.delete_mode.is_some() {
            return refuse(format!(
                "{model_name} overlays a {} relation and must not declare delete_mode",
                model.owner
            ));
        }
        if declares_delete {
            return refuse(format!(
                "{model_name} overlays a {} relation and must not declare delete",
                model.owner
            ));
        }
        return Ok(());
    }
    if declares_delete && model.delete_mode.is_none() {
        return refuse(format!("{model_name} declares delete without delete_mode"));
    }
    Ok(())
}

fn validate_internal_relation_vocabulary(
    manifest: &PackageManifest<impl Sized>,
) -> Result<(), ManifestError> {
    let mut coordinates = BTreeMap::<(SourceName, SourceName), String>::new();
    for (model_id, model) in &manifest.models {
        if CONTROL_OWNED_RELATION_TABLES.contains(&model.table.as_str()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidManifest,
                format!(
                    "model {model_id} uses reserved control relation {}.{}",
                    model.schema, model.table
                ),
            ));
        }
        if is_history_table_name(model.table.as_str()) {
            return Err(reserved_history_name(
                &format!("model {model_id}"),
                model.schema.as_str(),
                model.table.as_str(),
            ));
        }
        if let Some(existing) = coordinates.insert(
            (model.schema.clone(), model.table.clone()),
            format!("model {model_id}"),
        ) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidManifest,
                format!(
                    "{existing} and model {model_id} classify the same relation {}.{}",
                    model.schema, model.table
                ),
            ));
        }
    }
    for (relation_id, relation) in &manifest.internal_relations {
        if CONTROL_OWNED_RELATION_TABLES.contains(&relation.table.as_str()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidManifest,
                format!(
                    "internal relation {relation_id} uses reserved control relation {}.{}",
                    relation.schema, relation.table
                ),
            ));
        }
        // A history table takes its table name as its CDC exclusion relation id.
        if is_history_table_name(relation_id.as_str())
            || is_history_table_name(relation.table.as_str())
        {
            return Err(reserved_history_name(
                &format!("internal relation {relation_id}"),
                relation.schema.as_str(),
                relation.table.as_str(),
            ));
        }
        if manifest.models.contains_key(relation_id) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidManifest,
                format!("relation {relation_id} cannot be both a model and CDC-excluded"),
            ));
        }
        if let Some(existing) = coordinates.insert(
            (relation.schema.clone(), relation.table.clone()),
            format!("CDC-excluded relation {relation_id}"),
        ) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidManifest,
                format!(
                    "{existing} and CDC-excluded relation {relation_id} classify the same relation {}.{}",
                    relation.schema, relation.table
                ),
            ));
        }
    }
    Ok(())
}

/// Refuse an authored name that ends with the reserved history suffix.
fn reserved_history_name(subject: &str, schema: &str, table: &str) -> ManifestError {
    ManifestError::for_object(
        ManifestErrorType::InvalidManifest,
        format!(
            "{subject} uses {schema}.{table}, but the {HISTORY_TABLE_SUFFIX} suffix is reserved for history tables"
        ),
        format!("{schema}.{table}"),
    )
}

fn validate_routes(routes: &RoutesDeclaration) -> Result<(), ManifestError> {
    let invalid = |detail: String| {
        Err(ManifestError::new(
            ManifestErrorType::InvalidManifest,
            detail,
        ))
    };
    if let Some(prefix) = &routes.path_prefix {
        let segments = prefix.strip_prefix('/').map(|rest| rest.split('/'));
        if !segments.is_some_and(|mut segments| {
            segments.all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            })
        }) {
            return invalid(format!(
                "routes.path_prefix {prefix:?} must be one or more /segment parts of letters, digits, - and _"
            ));
        }
    }
    if let Some(prefix) = &routes.id_prefix
        && !prefix.is_empty()
        && !prefix.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
    {
        return invalid(format!(
            "routes.id_prefix {prefix:?} must be empty or lowercase kebab case"
        ));
    }
    Ok(())
}

fn validate_component_groups(
    manifest: &PackageManifest<impl Sized>,
    component_by_operation: &BTreeMap<LocalOperation, Option<&SourceName>>,
) -> Result<(), ManifestError> {
    if manifest.components.is_empty()
        && (!component_by_operation.is_empty() || manifest.custom_operations.is_empty())
    {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidComponent,
            "manifest declares no component requirements",
        ));
    }

    for (name, declaration) in &manifest.components {
        let mut seen = BTreeSet::new();
        for connection in &declaration.connections {
            if !manifest.connections.contains_key(connection.as_str()) || !seen.insert(connection) {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidConnection,
                    format!(
                        "component {name} declares an unknown or repeated external connection {connection}"
                    ),
                ));
            }
        }
    }

    let implicit = (manifest.components.len() == 1)
        .then(|| manifest.components.keys().next().expect("one component"));
    let mut grouped = manifest
        .components
        .keys()
        .map(|name| (name, 0_usize))
        .collect::<BTreeMap<_, _>>();
    for (operation, requested) in component_by_operation {
        let component = match requested {
            Some(name) => {

                *name
            }
            None => implicit.ok_or_else(|| {
                ManifestError::new(
                    ManifestErrorType::InvalidComponent,
                    format!(
                        "operation {operation} must name a component when the manifest declares multiple components"
                    ),
                )
            })?,
        };
        let Some(count) = grouped.get_mut(component) else {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidComponent,
                format!("operation {operation} references unknown component {component}"),
            ));
        };
        *count += 1;
    }
    if let Some((component, _)) = grouped.iter().find(|(_, count)| **count == 0) {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidComponent,
            format!("component {component} groups no operations"),
        ));
    }
    Ok(())
}

fn validate_custom_operation(
    manifest: &PackageManifest<impl Sized>,
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
) -> Result<(), ManifestError> {
    if operation.changes == Some(true)
        && (operation.type_ != OperationType::Projection
            || operation
                .lists
                .as_ref()
                .is_none_or(|lists| lists.model.is_none() || lists.key_field.len() != 1))
    {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "{operation_name} changes needs a read with lists, a model, and exactly one key field"
            ),
        ));
    }
    if operation.sync == Some(true) && operation.changes != Some(true) {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation_name} screen sync requires the read to support changes"),
        ));
    }
    match (operation.visibility(), operation.permission()) {
        (OperationVisibility::Public, Some(permission)) if permission == operation_name => {}
        (OperationVisibility::Public, _) => {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "public operation {operation_name} permission must equal its package-local identity"
                ),
            ));
        }
        (OperationVisibility::Private, None) => {}
        (OperationVisibility::Private, Some(_)) => {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!("private operation {operation_name} must not declare a permission"),
            ));
        }
    }

    validate_custom_operation_type(manifest, operation_name, operation)?;
    validate_custom_operation_input(operation_name, operation)?;
    if let Some(result) = &operation.result {
        // No paging contract exists for a custom operation. Page belongs to
        // the generated query, which tests its cursor, limit and envelope.
        if result.class == ResultClass::Page {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{} {operation_name} must not declare result class page; page belongs to the generated query",
                    operation.type_.as_str()
                ),
            ));
        }
        validate_contract_fields(operation_name, "result", &result.fields)?;
        validate_signed_reads(operation_name, operation.visibility, result)?;
    }
    validate_custom_operation_errors(operation_name, operation)?;
    validate_static_sql_declarations(manifest, operation_name, operation)
}

fn validate_signed_reads(
    operation: &LocalOperation,
    visibility: OperationVisibility,
    result: &CustomOperationResultDeclaration,
) -> Result<(), ManifestError> {
    for (path, read) in &result.signed_reads {
        let field = result.fields.iter().find(|field| field.path == *path);
        if visibility != OperationVisibility::Public
            || field.is_none_or(|field| field.ty != wamn_scalar::SqlValueType::Uuid)
            || read.lifetime_seconds().is_err()
        {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{operation} signed read {path} must name a UUID result field of a public operation with a lifetime of 1 through 900 seconds"
                ),
            ));
        }
    }
    Ok(())
}

fn base_dependency_count(manifest: &PackageManifest<impl Sized>, name: &LocalOperation) -> usize {
    manifest
        .base_dependencies
        .values()
        .filter(|dependency| dependency.operations.contains(name))
        .count()
}

fn validate_custom_operation_type(
    manifest: &PackageManifest<impl Sized>,
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
) -> Result<(), ManifestError> {
    if !operation.type_.subscribes() && (operation.topics.is_some() || operation.role.is_some()) {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "{operation_name}: only event handlers and screen topics can declare topics, and only event handlers can declare a role"
            ),
        ));
    }
    if (operation.type_ == OperationType::EventHandler || operation.claims())
        && !operation.begins_host_transaction()
        && (operation.declares_local_sql() || base_dependency_count(manifest, operation_name) > 0)
    {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "{operation_name} must declare transaction = explicit_per_input because it declares SQL or shares its name with a pinned base operation"
            ),
        ));
    }
    match operation.type_ {
        OperationType::Projection => {
            if operation.result.is_none() {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidOperation,
                    format!("projection {operation_name} must declare a typed result"),
                ));
            }
            refuse_command_only_fields(operation_name, operation)?;
            // A read carries no request identity (docs/architecture/execution.md).
            if operation
                .input
                .fields
                .iter()
                .any(|field| field.path == "request_id")
            {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidOperation,
                    format!(
                        "projection {operation_name} must not declare request_id: a read carries no request identity"
                    ),
                ));
            }
        }
        OperationType::Command => {
            if operation.result.is_none() {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidOperation,
                    format!("command {operation_name} must declare a result"),
                ));
            }
            validate_command_idempotence(operation_name, operation)?;
            match (
                operation.declares_local_sql(),
                operation.transaction,
                operation.automatic_retry,
            ) {
                (_, Some(CommandTransaction::ExplicitPerInput), Some(false))
                | (false, None, None) => {}
                (false, None, Some(false)) if operation.claims() => {}
                (true, Some(_), Some(true)) => {
                    return Err(ManifestError::new(
                        ManifestErrorType::InvalidOperation,
                        format!("command {operation_name} must not retry automatically"),
                    ));
                }
                _ => {
                    return Err(ManifestError::new(
                        ManifestErrorType::InvalidOperation,
                        format!(
                            "command {operation_name} transaction and automatic_retry must be declared together"
                        ),
                    ));
                }
            }
        }
        OperationType::EventHandler | OperationType::ScreenTopic => {
            let screen = operation.type_ == OperationType::ScreenTopic;
            let subscription = if screen {
                "screen topic"
            } else {
                "event handler"
            };
            let topics = operation.topics.as_deref().unwrap_or_default();
            let invalid = |reason: &str| {
                ManifestError::new(
                    ManifestErrorType::InvalidOperation,
                    format!("{subscription} {operation_name} {reason}"),
                )
            };
            if screen {
                if topics.is_empty() {
                    return Err(invalid("requires topics"));
                }
                if operation.visibility != OperationVisibility::Public
                    || operation.role.is_some()
                    || operation.component.is_some()
                    || !operation.declares_no_sql()
                    || manifest.routes.operations.contains_key(operation_name)
                    || !operation.input.fields.is_empty()
                    || operation.input.line.is_some()
                    || operation.input.raw_body_maximum.is_some()
                    || operation.input.envelope.is_some()
                    || operation.result.is_some()
                    || operation.changes.is_some()
                    || operation.sync.is_some()
                    || operation.lists.is_some()
                    || operation.changes_source.is_some()
                {
                    return Err(invalid(
                        "must be public and declare only topics, label and description",
                    ));
                }
            } else if topics.is_empty() || operation.role.is_none() {
                return Err(invalid("requires topics and a role"));
            }
            for (index, topic) in topics.iter().enumerate() {
                if topics[..index].iter().any(|other| topic.overlaps(other)) {
                    return Err(invalid(&format!("has overlapping topic {topic}")));
                }
                if screen
                    && matches!(
                        topic.source,
                        crate::event_topic::EventSource::DataChange { .. }
                    )
                {
                    return Err(invalid("cannot subscribe to Data change"));
                }
                if topic.package == manifest.package.id
                    && let crate::event_topic::EventSource::DataChange { model, .. } = &topic.source
                    && !crate::package_schema::captured_models(manifest)
                        .any(|(name, _)| name == model)
                {
                    return Err(invalid(&format!(
                        "requires an owned captured model for {topic}"
                    )));
                }
            }
            if !screen
                && (operation.visibility != OperationVisibility::Private
                    || operation.result.is_some())
            {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidOperation,
                    format!(
                        "event handler {operation_name} must be private and have no outward result"
                    ),
                ));
            }
            refuse_command_only_fields(operation_name, operation)?;
        }
        OperationType::Get
        | OperationType::Query
        | OperationType::Create
        | OperationType::Update
        | OperationType::Delete => {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{operation_name} must declare projection, command, event_handler or screen_topic"
                ),
            ));
        }
    }
    Ok(())
}

/// The optimistic-concurrency guard one state-idempotent command declares.
const EXPECTED_REVISION_FIELD: &str = "expected_row_version";

/// Refuse a command that never says how it survives a repeat.
///
/// A command that says nothing reruns its work on a repeat. It then returns
/// whatever the rows hold at that moment, not what the original call returned.
///
/// A command with SQL declares `claim` or `state`. A command with no SQL can
/// declare `stateless`.
fn validate_command_idempotence(
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
) -> Result<(), ManifestError> {
    let Some(idempotent_by) = &operation.idempotent_by else {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "command {operation_name} must declare idempotent_by as exactly one of three. \
                 \"claim\": the generated export claims the key of a non-null text \
                 value.idempotency_key input in the write log, and a repeat answers the stored \
                 result. {{\"state\": {{\"guards\"}}}}: for a command that creates no \
                 identity, so insert no row, and map each guarded relation to \
                 the input field carrying its expected version, such as \
                 {EXPECTED_REVISION_FIELD}. \"stateless\": for a command that declares \
                 no connection, relations or statements"
            ),
        ));
    };
    match idempotent_by {
        CommandIdempotence::Stateless => {
            if operation.declares_local_sql() {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidOperation,
                    format!(
                        "command {operation_name} is stateless and declares SQL; a command with \
                         SQL declares idempotent_by as claim or state"
                    ),
                ));
            }
        }
        CommandIdempotence::Claim => {
            if operation.idempotency_key_field().is_none() {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidOperation,
                    format!(
                        "command {operation_name} is idempotent by claim and declares no non-null \
                         text idempotency_key or value.idempotency_key input"
                    ),
                ));
            }
        }
        CommandIdempotence::State(state) => {
            refuse_inserted_row(operation_name, operation, "state")?;
            validate_state_guards(operation_name, operation, state)?;
        }
    }
    Ok(())
}

/// Make sure that every row version a state-idempotent command relies on is named.
///
/// The guarded relation is one the operation already declares, and the version
/// field is one its input already takes. Both are named here, so the emitted
/// test says which row the guard protects instead of implying it.
fn validate_state_guards(
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
    state: &StateGuardDeclaration,
) -> Result<(), ManifestError> {
    if state.guards.is_empty() {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("command {operation_name} is idempotent by state and guards no relation"),
        ));
    }
    for (relation, field) in &state.guards {
        // An authored manifest states no relation, and generation tests the
        // guard against the relations it derives.
        if !operation.relations.is_empty()
            && !operation
                .relations
                .iter()
                .any(|candidate| candidate.table == *relation)
        {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "command {operation_name} guards {relation}, which is not one of its declared relations"
                ),
            ));
        }
        if !operation
            .input
            .fields
            .iter()
            .any(|candidate| candidate.path == *field)
        {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "command {operation_name} guards {relation} with {field}, which is not one of its input fields"
                ),
            ));
        }
    }
    Ok(())
}

/// Refuse the row a command outside the claim shape must not insert.
///
/// A command that is idempotent by state owns no claim in the write log, so a
/// repeat would insert its row again. It therefore inserts no row of its own.
fn refuse_inserted_row(
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
    declared: &str,
) -> Result<(), ManifestError> {
    if let Some(relation) = operation.relations.iter().find(|relation| relation.insert) {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "command {operation_name} is idempotent by {declared} and inserts into {}.{}. A command that writes its own row writes state under an identity it owns, so declare idempotent_by claim",
                relation.schema, relation.table
            ),
        ));
    }
    Ok(())
}

fn refuse_command_only_fields(
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
) -> Result<(), ManifestError> {
    if (operation.type_ == OperationType::Projection && operation.transaction.is_some())
        || operation.automatic_retry.is_some()
        || operation.idempotent_by.is_some()
    {
        let fields = if operation.type_ == OperationType::Projection {
            "transaction, automatic_retry or idempotent_by"
        } else {
            "automatic_retry or idempotent_by"
        };
        Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation_name} cannot declare {fields}"),
        ))
    } else {
        Ok(())
    }
}

fn validate_custom_operation_input(
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
) -> Result<(), ManifestError> {
    let input = &operation.input;
    // An input may be empty: a read whose only member was its request
    // identity has nothing left to send.
    if !input.fields.is_empty() {
        validate_contract_fields(operation_name, "input", &input.fields)?;
    }
    let envelope_fields = [input.raw_body_maximum.is_some(), input.envelope.is_some()];
    if (operation.claims() || envelope_fields.iter().any(|present| *present))
        && !envelope_fields.iter().all(|present| *present)
    {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation_name} public-envelope bounds must be declared as one complete set"),
        ));
    }
    if input.raw_body_maximum == Some(0) {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation_name} raw body maximum must be positive"),
        ));
    }
    if operation.type_ == OperationType::Command
        && input
            .envelope
            .as_ref()
            .is_some_and(|limit| limit.minimum > 1)
    {
        return Err(ManifestError::for_object(
            ManifestErrorType::InvalidOperation,
            "command envelope minimum must be 1 because the host sends one element at a time",
            operation_name.as_str(),
        ));
    }
    for (name, limit) in [("envelope", &input.envelope), ("line", &input.line)] {
        if let Some(limit) = limit
            && (limit.minimum == 0 || limit.maximum < limit.minimum)
        {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!("{operation_name} {name} bounds must be a positive closed interval"),
            ));
        }
    }
    Ok(())
}

fn validate_contract_fields(
    operation_name: &LocalOperation,
    contract: &str,
    fields: &[ContractFieldDeclaration],
) -> Result<(), ManifestError> {
    if fields.is_empty() {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation_name} {contract} must declare at least one typed field"),
        ));
    }
    let mut paths = BTreeSet::new();
    for field in fields {
        validate_contract_path(&field.path, operation_name)?;
        if !paths.insert(field.path.as_str()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!("{operation_name} {contract} repeats field {}", field.path),
            ));
        }
        if !field.values.is_empty()
            && (field.ty != wamn_scalar::SqlValueType::Text
                || field.values.iter().any(String::is_empty)
                || field.values.iter().collect::<BTreeSet<_>>().len() != field.values.len())
        {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{operation_name} {contract} field {} has invalid closed text values",
                    field.path
                ),
            ));
        }
        // An application integer is int32 by default, and int64 is opt-in, so a
        // revision carries either width.
        if field.revision.is_revision()
            && !matches!(
                field.ty,
                wamn_scalar::SqlValueType::Int32 | wamn_scalar::SqlValueType::Int64
            )
        {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{operation_name} {contract} field {} marks a revision that is neither int32 nor int64",
                    field.path
                ),
            ));
        }
        // A revision names the record of one sibling input, and that input
        // names its model, so a client knows which chosen row supplies it.
        if let Some(record) = field.revision.guards()
            && !fields
                .iter()
                .any(|named| named.path == record && named.references.is_some())
        {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{operation_name} {contract} field {} is the revision of {record}, which must name an input that references a model",
                    field.path
                ),
            ));
        }
    }
    Ok(())
}

fn validate_contract_path(
    path: &str,
    operation_name: &LocalOperation,
) -> Result<(), ManifestError> {
    if crate::is_contract_path(path) {
        Ok(())
    } else {
        Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation_name} has invalid contract field path {path}"),
        ))
    }
}
fn validate_custom_operation_errors(
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
) -> Result<(), ManifestError> {
    if operation.type_.subscribes() {
        if operation.errors.is_none()
            && operation.error_details.is_empty()
            && operation.constraint_errors.is_empty()
        {
            return Ok(());
        }
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "{} {operation_name} must not declare errors",
                operation.type_.as_str()
            ),
        ));
    }
    let declared = operation.errors.as_deref().unwrap_or_default();
    let errors = declared
        .iter()
        .map(SourceName::as_str)
        .collect::<BTreeSet<_>>();
    if errors.is_empty() || errors.len() != declared.len() {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation_name} errors must be nonempty and unique"),
        ));
    }
    let has_permission_refusal = errors.contains("permission_denied");
    if has_permission_refusal != (operation.visibility == OperationVisibility::Public) {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "{operation_name} permission_denied must be present exactly for public visibility"
            ),
        ));
    }
    let authored_errors = errors
        .iter()
        .copied()
        .filter(|error| shared_custom_error_detail(operation, error).is_none())
        .collect::<BTreeSet<_>>();
    if !authored_errors
        .iter()
        .all(|error| operation.error_details.contains_key(*error))
    {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation_name} needs details for each business error"),
        ));
    }
    for (error, detail) in &operation.error_details {
        if !errors.contains(error.as_str()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!("{operation_name} has details for undeclared error {error}"),
            ));
        }
        if let Some((required, optional)) = shared_custom_error_detail(operation, error.as_str()) {
            validate_detail_keys(operation_name, error.as_str(), detail, required, optional)?;
        }
        if operation
            .constraint_errors
            .values()
            .any(|mapped| mapped == error)
        {
            validate_detail_keys(
                operation_name,
                error.as_str(),
                detail,
                &[OperationErrorDetailKey::Constraint],
                &[],
            )?;
        } else {
            validate_unconstrained_detail_keys(operation_name, error.as_str(), detail)?;
        }
    }
    let mut mapped_errors = BTreeSet::new();
    for (constraint, error) in &operation.constraint_errors {
        if !errors.contains(error.as_str()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{operation_name} constraint {constraint} maps to undeclared error {error}"
                ),
            ));
        }
        if AccessOperationErrorLiteral::from_literal(error.as_str())
            .is_some_and(AccessOperationErrorLiteral::is_reserved)
        {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{operation_name} constraint {constraint} must not redefine reserved error {error}"
                ),
            ));
        }
        if !mapped_errors.insert(error.as_str()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!("{operation_name} maps more than one constraint to error {error}"),
            ));
        }
    }
    Ok(())
}

pub fn custom_operation_error_detail(
    operation: &CustomOperationDeclaration,
    error: &str,
) -> OperationErrorDetailDeclaration {
    if let Some(detail) = operation.error_details.get(error) {
        return detail.clone();
    }
    if let Some((required, optional)) = shared_custom_error_detail(operation, error) {
        return OperationErrorDetailDeclaration {
            required: required.to_vec(),
            optional: optional.to_vec(),
            text: None,
        };
    }
    unreachable!("manifest validation closed custom-operation error details")
}

type ErrorDetailKeys = (
    &'static [OperationErrorDetailKey],
    &'static [OperationErrorDetailKey],
);

fn shared_custom_error_detail(
    operation: &CustomOperationDeclaration,
    error: &str,
) -> Option<ErrorDetailKeys> {
    let code = AccessOperationErrorLiteral::from_literal(error)?;
    if !code.is_reserved()
        || (code == AccessOperationErrorLiteral::CursorExpired && operation.changes != Some(true))
    {
        return None;
    }
    let takes_bounds = operation.input.envelope.is_some() || operation.input.line.is_some();
    Some(platform_error_detail(code, takes_bounds))
}

fn validate_unconstrained_detail_keys(
    operation: &LocalOperation,
    code: &str,
    detail: &OperationErrorDetailDeclaration,
) -> Result<(), ManifestError> {
    let required = detail.required.iter().copied().collect::<BTreeSet<_>>();
    let optional = detail.optional.iter().copied().collect::<BTreeSet<_>>();
    if required.len() == detail.required.len()
        && optional.len() == detail.optional.len()
        && required.is_disjoint(&optional)
    {
        Ok(())
    } else {
        Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation} error {code} repeats or conflicts structured-detail keys"),
        ))
    }
}

fn validate_static_sql_declarations(
    manifest: &PackageManifest<impl Sized>,
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
) -> Result<(), ManifestError> {
    let has_statements = !operation.statements.is_empty();
    let matching_dependencies = base_dependency_count(manifest, operation_name);
    if matching_dependencies > 1 {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "{operation_name} is ambiguous across {matching_dependencies} base dependencies"
            ),
        ));
    }
    if !operation.declares_local_sql() {
        if operation.type_.subscribes() {
            return Ok(());
        }
        if operation.type_ == OperationType::Command
            && (matching_dependencies == 1
                || operation.idempotent_by == Some(CommandIdempotence::Stateless)
                || operation.claims())
        {
            return Ok(());
        }
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "{operation_name} must declare local static SQL or an exact same-operation dependency composition"
            ),
        ));
    }
    // An authored manifest states no relation: generation derives them from
    // the statements, and the compiled manifest carries them.
    let (Some(connection), true) = (operation.connection.as_ref(), has_statements) else {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "{operation_name} local SQL connection and statements must be declared together, and relations only with them"
            ),
        ));
    };

    if connection != "postgres" && !manifest.connections.contains_key(connection.as_str()) {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation_name} references unknown connection {connection}"),
        ));
    }
    validate_static_sql_relations(operation_name, &operation.relations)?;
    validate_static_sql_statements(operation_name, &operation.statements)
}

fn validate_static_sql_relations(
    operation_name: &LocalOperation,
    declarations: &[StaticSqlRelationDeclaration],
) -> Result<(), ManifestError> {
    let mut relations = BTreeSet::new();
    for relation in declarations {
        if !relations.insert((relation.schema.as_str(), relation.table.as_str())) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{operation_name} repeats relation {}.{}",
                    relation.schema, relation.table
                ),
            ));
        }
        validate_named_values(operation_name, "constraint", &relation.constraints)?;
    }
    Ok(())
}

fn validate_static_sql_statements(
    operation_name: &LocalOperation,
    statements: &BTreeMap<SourceName, StaticSqlStatementDeclaration>,
) -> Result<(), ManifestError> {
    let mut statement_paths = BTreeSet::new();
    let mut row_symbols = BTreeMap::new();
    for (name, statement) in statements {
        if rust_identifier(name.as_str()).is_none() {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidIdentity,
                format!("static SQL statement `{name}` is not a usable Rust identifier"),
            ));
        }
        let row_symbol = format!("{}Row", rust_type_identifier(name.as_str()));
        if let Some(existing) = row_symbols.insert(row_symbol.clone(), name.as_str()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{operation_name} statements {existing} and {name} collide at Rust row {row_symbol}"
                ),
            ));
        }
        if !statement_paths.insert(statement.path.as_str()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!(
                    "{operation_name} repeats static SQL path {}",
                    statement.path
                ),
            ));
        }
        validate_static_sql_values(operation_name, name, "parameter", &statement.parameters)?;
        validate_static_sql_values(operation_name, name, "row", &statement.row)?;
        if statement.row.is_empty() {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!("{operation_name}.{name} must declare a typed result row"),
            ));
        }
    }
    Ok(())
}

fn validate_named_values(
    operation: &LocalOperation,
    type_: &str,
    values: &[SourceName],
) -> Result<(), ManifestError> {
    let unique = values.iter().collect::<BTreeSet<_>>();
    if unique.len() != values.len() {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation} repeats a declared {type_} name"),
        ));
    }
    Ok(())
}

fn validate_static_sql_values(
    operation: &LocalOperation,
    statement: &SourceName,
    type_: &str,
    values: &[StaticSqlValueDeclaration],
) -> Result<(), ManifestError> {
    let mut names = BTreeSet::new();
    for value in values {
        if rust_identifier(value.name.as_str()).is_none() {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidIdentity,
                format!(
                    "{operation}.{statement} {type_} `{}` is not a usable Rust identifier",
                    value.name
                ),
            ));
        }
        if !names.insert(value.name.as_str()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!("{operation}.{statement} repeats {type_} {}", value.name),
            ));
        }
    }
    Ok(())
}

pub fn access_operation_error_detail(
    action: CrudAction,
    code: AccessOperationErrorLiteral,
) -> OperationErrorDetailDeclaration {
    let (required, optional) = platform_error_detail(code, action == CrudAction::Query);
    OperationErrorDetailDeclaration {
        required: required.to_vec(),
        optional: optional.to_vec(),
        text: None,
    }
}
fn platform_error_detail(code: AccessOperationErrorLiteral, takes_bounds: bool) -> ErrorDetailKeys {
    use AccessOperationErrorLiteral as Code;
    use OperationErrorDetailKey as Key;

    match code {
        Code::InvalidInput if takes_bounds => {
            (&[Key::Field], &[Key::Minimum, Key::Maximum, Key::Observed])
        }
        // A key rebound to a different request names the field that
        // carried it, exactly as any other refused input does.
        Code::InvalidInput | Code::IdempotencyConflict => (&[Key::Field], &[]),
        Code::NotFound => (&[Key::Field, Key::Id], &[]),
        Code::ConcurrencyConflict => (&[Key::ExpectedRowVersion, Key::ObservedRowVersion], &[]),
        Code::UniqueViolation
        | Code::ForeignKeyViolation
        | Code::CheckViolation
        | Code::ExclusionViolation => (&[Key::Constraint], &[]),
        Code::PermissionDenied => (&[Key::Operation], &[]),
        Code::Retry | Code::Timeout | Code::InternalError | Code::CursorExpired => (&[], &[]),
    }
}

fn validate_detail_keys(
    operation: &LocalOperation,
    code: &str,
    detail: &OperationErrorDetailDeclaration,
    required: &[OperationErrorDetailKey],
    optional: &[OperationErrorDetailKey],
) -> Result<(), ManifestError> {
    let actual_required = detail.required.iter().copied().collect::<BTreeSet<_>>();
    let actual_optional = detail.optional.iter().copied().collect::<BTreeSet<_>>();
    let valid = actual_required.len() == detail.required.len()
        && actual_optional.len() == detail.optional.len()
        && actual_required.is_disjoint(&actual_optional)
        && actual_required == required.iter().copied().collect()
        && actual_optional == optional.iter().copied().collect();
    if valid {
        Ok(())
    } else {
        Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!("{operation} error {code} must declare its exact structured-detail keys"),
        ))
    }
}

/// Construct the one canonical package-qualified identity for a local operation.
pub fn canonical_operation_identity(
    package: &PackageIdentity,
    local_operation: &LocalOperation,
) -> Result<crate::registered_operation::RegisteredOperation, ManifestError> {
    crate::operation_token(&package.id, &package.version, local_operation)
        .map_err(|error| ManifestError::new(ManifestErrorType::InvalidIdentity, error.to_string()))
}

fn validate_base_dependencies(manifest: &PackageManifest<impl Sized>) -> Result<(), ManifestError> {
    let mut packages = BTreeSet::new();
    for (alias, requirement) in &manifest.base_dependencies {
        if requirement.package == manifest.package.id {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidIdentity,
                format!("base dependency {alias} must not name the owning package"),
            ));
        }
        if !packages.insert(requirement.package.as_str()) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidIdentity,
                format!(
                    "base package {} has more than one alias",
                    requirement.package
                ),
            ));
        }
        if requirement.version.as_str().bytes().any(|byte| {
            byte.is_ascii_whitespace()
                || matches!(byte, b'*' | b'^' | b'~' | b'<' | b'>' | b'=' | b',' | b'|')
        }) {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidIdentity,
                format!("base dependency {alias} version must be exact, not a range"),
            ));
        }
        if requirement.operations.is_empty() {
            return Err(ManifestError::new(
                ManifestErrorType::InvalidOperation,
                format!("base dependency {alias} must require at least one operation"),
            ));
        }
        let mut operations = BTreeSet::new();
        for operation in &requirement.operations {
            if !operations.insert(operation) {
                return Err(ManifestError::new(
                    ManifestErrorType::InvalidOperation,
                    format!("base dependency {alias} repeats operation {operation}"),
                ));
            }
        }
    }
    Ok(())
}

/// Spell one singular snake_case name as a Rust 2024 identifier.
///
/// A keyword takes a trailing underscore, so `type` becomes `type_`.
/// An authored name never ends with an underscore, so the spelling is lossless.
/// Manifest and catalog validation reject path keywords that cannot be raw identifiers.
pub fn rust_identifier(value: &str) -> Option<String> {
    const RAW_INELIGIBLE: [&str; 3] = ["crate", "self", "super"];
    const KEYWORDS: [&str; 49] = [
        "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "do",
        "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in",
        "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
        "return", "static", "struct", "trait", "true", "try", "type", "typeof", "union", "unsafe",
        "unsized", "use", "virtual", "where", "while", "yield",
    ];
    if RAW_INELIGIBLE.contains(&value) {
        None
    } else if KEYWORDS.contains(&value) {
        Some(format!("{value}_"))
    } else {
        Some(value.to_owned())
    }
}

/// The authored name that a Rust spelling of [`rust_identifier`] stands for.
pub fn authored_name(rust: &str) -> &str {
    rust.strip_suffix('_').unwrap_or(rust)
}

#[cfg(test)]
mod tests {
    use super::rust_identifier;

    #[test]
    fn screen_topic_declarations() {
        use serde_json::json;
        let document = json!({
            "package": {"id":"overlay","version":"1.0.0"},
            "models":{}, "components":{}, "connections":{},
            "custom_operations":{"reading.live":{
                "type":"screen_topic", "permission":"reading.live", "visibility":"public",
                "input":{"fields":[]}, "topics":["device.reading.*"], "label":"Live"
            }}
        });
        let parse = |doc: &serde_json::Value| {
            super::PackageManifest::<()>::from_authored_slice(&serde_json::to_vec(doc).unwrap())
        };
        assert!(parse(&document).unwrap().declares_no_sql());
        for (field, value) in [
            ("topics", json!(null)),
            ("topics", json!([])),
            ("topics", json!(["device.wamn.cdc.item.*"])),
            ("topics", json!(["device.reading.*", "device.reading.new"])),
            ("component", json!("overlay")),
            ("connection", json!("postgres")),
            (
                "statements",
                json!({"read":{"path":"query/read.sql","parameters":[],"row":[],"fetch":"one"}}),
            ),
            ("transaction", json!("explicit_per_input")),
            (
                "input",
                json!({"fields":[{"path":"id","type":"uuid","nullable":false}]}),
            ),
            ("result", json!({"class":"one","fields":[]})),
            ("errors", json!(["invalid_input"])),
            ("error_text", json!({"invalid_input":"Invalid"})),
            ("constraint_errors", json!({"unique_id":"duplicate"})),
            ("automatic_retry", json!(false)),
            ("idempotent_by", json!("stateless")),
            ("changes", json!(false)),
            ("sync", json!(false)),
            ("lists", json!({"key_field":"id"})),
            ("role", json!("reader")),
            ("permission", json!("reading.other")),
            ("visibility", json!("private")),
        ] {
            let mut invalid = document.clone();
            let op = &mut invalid["custom_operations"]["reading.live"];
            if field == "visibility" {
                op["permission"] = json!(null);
            }
            op[field] = value;
            assert!(parse(&invalid).is_err(), "{field}");
        }
    }

    #[test]
    fn handler_subscriptions() {
        use serde_json::json;
        let mut document = json!({
            "package": {"id": "files", "version": "1.0.0"},
            "models": {"document": {
                "schema": "files", "table": "document", "owner": "files",
                "default_sort": {"field": "id", "direction": "ascending"},
                "audit_log": {"columns": [], "retention": "none"},
                "operations": {"query": {"permission": "document.query", "result": "page"}}
            }}, "connections": {}, "components": {"files": {}},
            "custom_operations": {"file.changed": {
                "type": "event_handler", "visibility": "private", "input": {"fields": []},
                "role": "reader", "topics": ["files.wamn.cdc.document.*", "other.wamn.cdc.item.update", "files.shared.>"]
            }}
        });
        let parse = |doc: &serde_json::Value| {
            super::PackageManifest::<()>::from_authored_slice(&serde_json::to_vec(doc).unwrap())
        };
        let manifest = parse(&document).unwrap();
        assert_eq!(
            super::PackageManifest::<()>::from_slice(&serde_json::to_vec(&manifest).unwrap())
                .unwrap(),
            manifest
        );
        for (field, value) in [
            ("automatic_retry", json!(false)),
            ("idempotent_by", json!("claim")),
            ("role", json!(null)),
            ("role", json!("Reader")),
            ("topics", json!([])),
            ("topics", json!(["files.wamn.cdc.missing.*"])),
            (
                "topics",
                json!([
                    "files.wamn.cdc.document.*",
                    "files.wamn.cdc.document.insert"
                ]),
            ),
            ("topics", json!(["files.shared.>", "files.*.done"])),
            ("errors", json!(["invalid_input"])),
            ("errors", json!([])),
        ] {
            let mut invalid = document.clone();
            invalid["custom_operations"]["file.changed"][field] = value;
            assert!(parse(&invalid).is_err(), "{field}");
        }
        for field in ["topics", "role"] {
            let mut command = document.clone();
            let op = &mut command["custom_operations"]["file.changed"];
            let extra = op[field].take();
            *op = json!({"type":"command","visibility":"private","idempotent_by":"stateless",
                "input":{"fields":[]},"result":{"class":"one","fields":[{"path":"id","type":"uuid","nullable":false}]},
                "errors":["invalid_input","internal_error"]});
            parse(&command).unwrap();
            command["custom_operations"]["file.changed"][field] = extra;
            assert!(parse(&command).is_err());
        }
        let mut sql = document.clone();
        let handler = &mut sql["custom_operations"]["file.changed"];
        handler["connection"] = json!("postgres");
        handler["statements"] = json!({"change": {
            "path": "change.sql", "fetch": "one", "row": [{"name":"id","type":"uuid"}]
        }});
        assert!(parse(&sql).is_err());
        sql["custom_operations"]["file.changed"]["transaction"] = json!("explicit_per_input");
        parse(&sql).unwrap();
        document["models"]["document"]["cdc"] = json!("excluded");
        assert!(parse(&document).is_err());
        let model = document["models"]["document"].as_object_mut().unwrap();
        model.remove("cdc");
        model.remove("audit_log");
        model.insert("owner".into(), json!("other"));
        assert_eq!(
            parse(&document).unwrap_err().error_type(),
            super::ManifestErrorType::InvalidOperation
        );
    }

    #[test]
    fn only_commands_refuse_an_envelope_minimum_above_one() {
        use super::{CustomOperationDeclaration, LocalOperation, validate_custom_operation_input};
        use serde_json::json;

        let name = LocalOperation::try_from(String::from("file.check")).unwrap();
        let operation = |type_: &str, minimum: u32| {
            serde_json::from_value::<CustomOperationDeclaration>(json!({
                "type": type_,
                "visibility": "private",
                "input": {
                    "fields": [],
                    "raw_body_maximum": 1024,
                    "envelope": {"minimum": minimum, "maximum": 10}
                }
            }))
            .unwrap()
        };
        let projection = operation("projection", 2);
        validate_custom_operation_input(&name, &projection).unwrap();

        let mut command = operation("command", 1);
        validate_custom_operation_input(&name, &command).unwrap();
        command.input.envelope.as_mut().unwrap().minimum = 2;
        let error = validate_custom_operation_input(&name, &command).unwrap_err();
        assert_eq!(
            error.error_type(),
            super::ManifestErrorType::InvalidOperation
        );
        assert_eq!(error.object(), Some("file.check"));
    }

    #[test]
    fn same_name_base_operations_require_a_transaction_for_claims_and_handlers() {
        use serde_json::json;
        let claim = json!({
            "type": "command", "visibility": "private", "idempotent_by": "claim",
            "input": {"fields": [{"path": "idempotency_key", "type": "text", "nullable": false}],
                "raw_body_maximum": 1024, "envelope": {"minimum": 1, "maximum": 10}},
            "result": {"class": "one", "fields": [{"path":"id","type":"uuid","nullable":false}]},
            "errors": ["invalid_input", "idempotency_conflict", "retry", "timeout", "internal_error"]
        });
        let handler = json!({
            "type": "event_handler", "visibility": "private", "input": {"fields": []},
            "role": "reader", "topics": ["files.shared.>"]
        });
        for operation in [claim, handler] {
            let manifest: super::PackageManifest<()> = serde_json::from_value(json!({
                "package": {"id": "files", "version": "1.0.0"},
                "base_dependencies": {"base": {
                    "package": "files_base", "version": "1.0.0",
                    "digest": wamn_digest::bytes_sha256(b"base"), "operations": ["file.changed"]
                }},
                "models": {}, "connections": {}, "components": {"files": {}},
                "custom_operations": {"file.changed": operation}
            }))
            .unwrap();
            let error = super::validate_operation_vocabulary(&manifest).unwrap_err();
            assert_eq!(
                error.error_type(),
                super::ManifestErrorType::InvalidOperation
            );
        }
    }

    #[test]
    fn a_handler_without_a_model_needs_a_base_or_no_transaction() {
        use serde_json::json;
        let base = json!({"base": {
            "package": "files_base", "version": "1.0.0",
            "digest": wamn_digest::bytes_sha256(b"base"), "operations": ["document.read"]
        }});
        for (bases, accepts_transaction) in [(json!({}), false), (base, true)] {
            let mut document = json!({
                "package": {"id": "files", "version": "1.0.0"}, "base_dependencies": bases,
                "models": {}, "connections": {}, "components": {"files": {}},
                "custom_operations": {"file.changed": {
                    "type": "event_handler", "visibility": "private", "input": {"fields": []},
                    "role": "reader", "topics": ["files.shared.>"]
                }}
            });
            let parse = |doc: &serde_json::Value| {
                super::PackageManifest::<()>::from_authored_slice(&serde_json::to_vec(doc).unwrap())
            };
            parse(&document).unwrap();
            document["custom_operations"]["file.changed"]["transaction"] =
                json!("explicit_per_input");
            assert_eq!(parse(&document).is_ok(), accepts_transaction);
            let handler = &mut document["custom_operations"]["file.changed"];
            handler["connection"] = json!("postgres");
            handler["statements"] = json!({"change": {
                "path": "change.sql", "fetch": "one", "row": [{"name":"id","type":"uuid"}]
            }});
            assert_eq!(
                parse(&document).unwrap_err().error_type(),
                super::ManifestErrorType::InvalidManifest
            );
        }
    }

    #[test]
    fn authored_private_operations_refuse_permission_tokens() {
        let mut document = serde_json::json!({
            "package": {"id": "files", "version": "1.0.0"},
            "models": {"document": {
                "schema": "files", "table": "document", "owner": "files",
                "default_sort": {"field": "id", "direction": "ascending"},
                "audit_log": {"columns": [], "retention": "none"},
                "operations": {"query": {
                    "permission": "document.query", "result": "page"
                }}
            }}, "connections": {}, "components": {"files": {}},
            "custom_operations": {"file.read": {
                "type": "command", "visibility": "public", "permission": "file.read",
                "idempotent_by": "stateless", "input": {"fields": []},
                "result": {"class": "one", "fields": [{"path": "id", "type": "uuid", "nullable": false}]},
                "errors": ["invalid_input", "permission_denied", "internal_error"]
            }}
        });
        super::PackageManifest::<()>::from_authored_slice(&serde_json::to_vec(&document).unwrap())
            .unwrap();

        let model = "/models/document";
        let parse_compiled = |document: &serde_json::Value| {
            super::PackageManifest::<()>::from_slice(&serde_json::to_vec(document).unwrap())
        };
        assert!(parse_compiled(&document).is_ok());
        let default_sort = document
            .pointer_mut(model)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("default_sort")
            .unwrap();
        for replacement in [None, Some(serde_json::Value::Null)] {
            if let Some(replacement) = replacement {
                document.pointer_mut(model).unwrap()["default_sort"] = replacement;
            }
            assert!(parse_compiled(&document).is_err());
        }
        document.pointer_mut(model).unwrap()["default_sort"] = default_sort;

        document["custom_operations"]["file.read"]["visibility"] = serde_json::json!("private");
        let error = super::PackageManifest::<()>::from_authored_slice(
            &serde_json::to_vec(&document).unwrap(),
        )
        .unwrap_err();
        assert_eq!(
            error.error_type(),
            super::ManifestErrorType::InvalidOperation
        );
    }

    #[test]
    fn component_connections_validate_declared_aliases() {
        let mut document = serde_json::json!({
            "package": {"id": "notify", "version": "1.0.0"},
            "models": {},
            "connections": {"api": {"interface": "wamn:connection/http@0.1.0", "mode": "write"}},
            "components": {"notify": {"connections": ["api"]}},
            "custom_operations": {"notify.send": {
                "type": "command", "visibility": "public", "permission": "notify.send",
                "idempotent_by": "stateless", "input": {"fields": []},
                "result": {"class": "one", "fields": [{"path": "id", "type": "uuid", "nullable": false}]},
                "errors": ["invalid_input", "permission_denied", "internal_error"]
            }}
        });
        let parse = |document: &serde_json::Value| {
            super::PackageManifest::<()>::from_authored_slice(
                &serde_json::to_vec(document).unwrap(),
            )
        };
        let manifest = parse(&document).unwrap();
        let connections = manifest
            .component_connections(&"notify".parse().unwrap())
            .unwrap();
        assert!(connections.iter().any(|connection| {
            connection.requirement_type == crate::ComponentConnectionType::Http
                && connection.mode == crate::ConnectionMode::Write
        }));
        for connections in [
            serde_json::json!(["missing"]),
            serde_json::json!(["api", "api"]),
        ] {
            document["components"]["notify"]["connections"] = connections;
            assert!(matches!(
                parse(&document).unwrap_err().error_type(),
                super::ManifestErrorType::InvalidConnection
            ));
        }
    }

    #[test]
    fn rust_2024_names_have_one_lossless_spelling_authority() {
        for keyword in ["type", "async", "await", "move"] {
            assert!(rust_identifier(keyword).is_some());
        }
        for raw_ineligible in ["crate", "self", "super"] {
            assert_eq!(rust_identifier(raw_ineligible), None);
        }
        assert!(rust_identifier("widget_id").is_some());
    }
}

/// Immutable package identity and sole operation-version coordinate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageIdentity {
    pub id: crate::PackageName,
    pub version: crate::package_version::PackageVersion,
}

/// The package name of the generated TypeScript client.
///
/// The name is authored, never inferred from an application path or a package
/// id, because it is what a browser application imports. Its presence is also
/// the opt-in: a package that states none emits no browser client at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientPackage {
    /// The package name, optionally targeted.
    pub name: crate::client_package_name::ClientPackageName,
}

/// The part of `wamn.json` that owns the version of each operation reference:
/// the package identity and the base dependencies. It reads a manifest with
/// any other members, so a reader that only resolves references needs no
/// complete manifest.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OperationOwners {
    pub package: PackageIdentity,
    #[serde(default)]
    pub base_dependencies: BTreeMap<SourceName, BaseDependencyRequirement>,
}

impl OperationOwners {
    /// Read the owners from the bytes of a `wamn.json`.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, ManifestError> {
        serde_json::from_slice(bytes).map_err(|source| {
            ManifestError::with_source(
                ManifestErrorType::InvalidManifest,
                "wamn.json names no package identity",
                source,
            )
        })
    }
}

/// Exact component bytes and local operation set bound to one base alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseDependencyRequirement {
    pub package: crate::PackageName,
    pub version: crate::package_version::PackageVersion,
    pub digest: wamn_digest::Digest,
    pub operations: Vec<LocalOperation>,
}

/// Behavior attached to one introspected relation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelDeclaration {
    pub schema: SourceName,
    pub table: SourceName,
    pub owner: crate::PackageName,
    pub default_sort: SortKey,
    #[serde(default)]
    pub field_owners: BTreeMap<String, crate::PackageName>,
    #[serde(default)]
    pub constraint_owners: BTreeMap<String, crate::PackageName>,
    #[serde(default)]
    pub server_owned_fields: Vec<String>,
    #[serde(default)]
    pub enum_fields: BTreeMap<String, Vec<String>>,
    /// The fewest characters a text column holds after a trim, keyed by
    /// column name. The generated export refuses a shorter value on its field,
    /// and the table carries the matching CHECK as the database guard.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub min_lengths: BTreeMap<String, u32>,
    /// Authored screen text for a column, keyed by column name.
    ///
    /// A model has no per-field object, because its fields come from
    /// introspection rather than from `wamn.json`. It addresses a column
    /// through a map, the way `enum_fields` does, and the text follows.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub field_text: BTreeMap<String, FieldText>,
    /// What fills a column other than the caller, keyed by column name, as
    /// `field_text` addresses its columns.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, ModelFieldDeclaration>,
    /// Record-history declaration. A relation-owning model requires it, and
    /// an overlay model inherits the declaration of the relation owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_log: Option<AuditLogDeclaration>,
    /// Omit this model from the PostgreSQL publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cdc: Option<CdcDisposition>,
    /// How a declared `delete` removes a row. Only a relation-owning model
    /// that declares the action declares the mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_mode: Option<DeleteMode>,
    pub operations: BTreeMap<CrudAction, OperationDeclaration>,
}

/// A target type a package runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// The cloud cluster.
    Cloud,
    /// A local device.
    Local,
}

/// One number sequence of a package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SequenceDeclaration {
    /// The default pattern. Env apply writes it once; an edited row keeps its
    /// own.
    pub pattern: String,
}

/// What fills one column of a model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelFieldDeclaration {
    /// The sequence whose next number the generated insert writes here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<SourceName>,
    /// The column's role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<FieldRole>,
}

/// A column role a model states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldRole {
    /// The operation caller: generated SQL fills it from the `app.user_id`
    /// claim.
    Actor,
}

impl ModelDeclaration {
    /// The column a sequence numbers, and the sequence, if the model has one.
    pub fn number_field(&self) -> Option<(&str, &SourceName)> {
        self.fields.iter().find_map(|(field, declaration)| {
            declaration
                .number
                .as_ref()
                .map(|sequence| (field.as_str(), sequence))
        })
    }

    /// The columns the caller fills, in column-name order.
    pub fn actor_fields(&self) -> impl Iterator<Item = &str> {
        self.fields
            .iter()
            .filter(|(_, declaration)| declaration.role == Some(FieldRole::Actor))
            .map(|(field, _)| field.as_str())
    }

    /// The actor column an update fills: the actor field named `updated_by`.
    /// An update never touches another actor field, such as `created_by`.
    pub fn update_actor_field(&self) -> Option<&str> {
        self.actor_fields().find(|field| *field == "updated_by")
    }
}

/// Closed delete mode of a model that declares the `delete` action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeleteMode {
    /// The row is removed. Its contents survive only in the record history.
    Hard,
    /// The row stays and carries the tombstone marker. Every generated read
    /// hides it.
    Tombstone,
}

/// The two reserved tombstone column names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TombstoneColumn {
    DeletedAt,
    DeletedBy,
}

impl TombstoneColumn {
    /// Both reserved names, time before actor.
    pub const ALL: [Self; 2] = [Self::DeletedAt, Self::DeletedBy];

    /// Reserved column spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DeletedAt => "deleted_at",
            Self::DeletedBy => "deleted_by",
        }
    }
}

/// Stamp columns and log retention of one relation-owning model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditLogDeclaration {
    pub columns: Vec<RecordHistoryColumn>,
    /// `none`, `unlimited`, or `P<n>D` with a positive whole number of days.
    pub retention: String,
}

/// The four reserved record-history column names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordHistoryColumn {
    CreatedAt,
    CreatedBy,
    UpdatedAt,
    UpdatedBy,
}

impl RecordHistoryColumn {
    /// Every reserved name, in trigger argument order.
    pub const ALL: [Self; 4] = [
        Self::CreatedAt,
        Self::CreatedBy,
        Self::UpdatedAt,
        Self::UpdatedBy,
    ];

    /// Reserved column spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CreatedAt => "created_at",
            Self::CreatedBy => "created_by",
            Self::UpdatedAt => "updated_at",
            Self::UpdatedBy => "updated_by",
        }
    }
}

/// Package-owned mechanism state that must never enter the CDC event plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InternalRelationDeclaration {
    pub schema: SourceName,
    pub table: SourceName,
    pub cdc: CdcDisposition,
}

/// An explicit exception to model change capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CdcDisposition {
    Excluded,
}

impl ModelDeclaration {
    /// The retention of a model whose declaration keeps a log.
    ///
    /// Only a relation-owning model declares `audit_log`, so an overlay model
    /// and a model with the retention `none` return `None`.
    pub fn log_retention(&self) -> Option<&str> {
        self.audit_log
            .as_ref()
            .map(|audit_log| audit_log.retention.as_str())
            .filter(|retention| *retention != NO_LOG_RETENTION)
    }

    /// Whether the query requests changes. By default, models with history do.
    pub fn changes_enabled(&self) -> bool {
        self.operations
            .get(&CrudAction::Query)
            .is_some_and(|query| {
                query
                    .changes
                    .unwrap_or_else(|| self.log_retention().is_some())
            })
    }

    /// Definition owner for one field, inheriting the relation owner when omitted.
    pub fn field_owner(&self, field: &str) -> &crate::PackageName {
        self.field_owners.get(field).unwrap_or(&self.owner)
    }

    /// The model's revision column: the one column its operations name as
    /// `revision_field`. Validation refuses a model whose operations name two.
    pub fn revision_field(&self) -> Option<&str> {
        self.operations
            .values()
            .find_map(|operation| operation.revision_field.as_deref())
    }
}

/// Closed generated CRUD action vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrudAction {
    Get,
    Query,
    Create,
    Update,
    Delete,
}

impl CrudAction {
    /// Canonical local action spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Query => "query",
            Self::Create => "create",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }

    /// Whether the action changes records and needs a host transaction.
    pub const fn changes_records(self) -> bool {
        matches!(self, Self::Create | Self::Update | Self::Delete)
    }
}

/// One generated operation's behavior and authority declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationDeclaration {
    /// Whether this query supports changes. Omitted means enabled for models with history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<bool>,
    pub permission: LocalOperation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<SourceName>,
    #[serde(default)]
    pub authored_sql: Option<AuthoredSqlDeclaration>,
    #[serde(default)]
    pub writable_fields: Vec<String>,
    /// The values a create accepts for a writable enum field, when it accepts
    /// fewer than the model declares.
    ///
    /// A WMS pallet can end `consumed`, but a new pallet is `available` or
    /// `held`, so its create states the two.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub revision_field: Option<String>,
    #[serde(default)]
    pub filters: Vec<FilterDeclaration>,
    /// The text fields a query's server search reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchDeclaration>,
    /// Result field that labels each query record. If absent, use its ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_field: Option<String>,
    #[serde(default)]
    pub sort: Option<SortDeclaration>,
    /// Authored screen text for the operation itself. A component exports the
    /// label, and the page that places the component decides where it goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub result: ResultClass,
}

/// Whether a registered operation may be bound to an external route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationVisibility {
    Public,
    Private,
}

/// Package-owned static SQL files for every declared query ordering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthoredSqlDeclaration {
    pub default: String,
    pub variants: Vec<AuthoredSqlVariant>,
}

/// One authored query file selected by a finite field/direction pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthoredSqlVariant {
    pub field: String,
    pub direction: CursorDirection,
    pub path: String,
}

/// The allowed result cardinalities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultClass {
    One,
    OptionalOne,
    Page,
    BoundedList,
}

impl ResultClass {
    /// The literal used in the package contract.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::One => "one",
            Self::OptionalOne => "optional_one",
            Self::Page => "page",
            Self::BoundedList => "bounded_list",
        }
    }
}

impl Serialize for ResultClass {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_unit_variant("ResultClass", *self as u32, self.as_str())
    }
}

/// Binding strategy for one query filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterDeclaration {
    pub field: String,
    /// How a value matches the column. Exact is the default and is left
    /// unstated, so a package that declares no mode keeps its bytes.
    #[serde(
        default,
        rename = "match",
        skip_serializing_if = "FilterMatch::is_exact"
    )]
    pub match_mode: FilterMatch,
    /// Whether every read applies the filter: a band. Only a range on a time
    /// field is one, and a request that sends it states its minimum.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    /// The band a read without the filter applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<FilterDefault>,
}

/// The default band of a required filter, as of the statement that reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterDefault {
    /// The band starts this many days before the statement, and has no end.
    pub last_days: u32,
}

/// The server search of one query: one string that any of the fields
/// contains, in any case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchDeclaration {
    pub fields: Vec<String>,
}

/// Finite query sorting vocabulary with at most one requested field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SortDeclaration {
    pub fields: Vec<String>,
    pub directions: Vec<CursorDirection>,
}

/// One field and direction used by deterministic keyset ordering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SortKey {
    pub field: String,
    pub direction: CursorDirection,
}

/// Stable secondary key whose direction inherits the selected primary sort.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TieBreakerDeclaration {
    pub field: String,
}

/// Closed sort direction vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorDirection {
    Ascending,
    Descending,
}

/// How generation publishes the route of each generated operation.
///
/// A route is `<path_prefix>/<model>/<action>`, with the attachment id
/// `<id_prefix>-<model>-<action>-http`, or `<model>-<action>-http` when the
/// prefix is empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutesDeclaration {
    /// Authored HTTP exposure for custom operations, keyed by local operation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub operations: BTreeMap<LocalOperation, HttpExposure>,
    /// The authentication modes of each route. Absent means `pat` and `session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_modes: Option<RouteAuthModes>,
    /// A path that every route starts with, such as `/acme`. Absent means none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_prefix: Option<String>,
    /// The start of each attachment id. Absent means none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_prefix: Option<String>,
}

/// An operation's HTTP identity. Schemas and hashes are compiled facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpExposure {
    pub id: crate::canonical_name::CanonicalName,
    pub path: String,
}

impl RoutesDeclaration {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Author-owned declarations for one package-local component group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentDeclaration {
    /// Allow calls to devices permitted for this application.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edge_connections: bool,
    /// Apply PostgreSQL's written join order to this component's guest transactions.
    /// Defaults to false. A composed component uses the overlay's declaration.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub written_join_order: bool,
    /// External connection aliases available to this component.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<crate::canonical_name::CanonicalName>,
    /// Private component exports outside the generated operation interfaces.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub exports:
        BTreeMap<crate::canonical_name::CanonicalName, crate::ComponentOperationDeclaration>,
    /// Parameters of a generated operation, keyed by its local name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters:
        BTreeMap<crate::canonical_name::CanonicalName, Vec<crate::ComponentParameterDeclaration>>,
}

pub fn custom_artifact_stem(operation: &LocalOperation) -> String {
    operation.as_str().replace('.', "_")
}

pub fn rust_type_identifier(value: &str) -> String {
    value
        .split('_')
        .map(|part| {
            let mut characters = part.chars();
            match characters.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + characters.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// Refuse screen text on the envelope bound, which has no screen.
///
/// The `line` bound owns the repeated group a form renders. The envelope is
/// the submission itself, and a label on it would be a member nothing reads.
fn validate_count_text(
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
) -> Result<(), ManifestError> {
    let Some(envelope) = &operation.input.envelope else {
        return Ok(());
    };
    if envelope.label.is_some() || envelope.description.is_some() {
        return Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            format!(
                "{operation_name} states screen text on its envelope bound, which has no screen. \
                 The line bound carries the repeated group's text."
            ),
        ));
    }
    Ok(())
}

/// Refuse a read that a table shows when it states no row key, and a `lists`
/// whose key or model the package does not declare.
///
/// A table names each row by its key: a load refuses a key it reads twice, and
/// an edit or a child table finds its row by it. A row position is no key,
/// because the same row moves when the list changes.
fn validate_lists(
    manifest: &PackageManifest<impl Sized>,
    operation_name: &LocalOperation,
    operation: &CustomOperationDeclaration,
) -> Result<(), ManifestError> {
    let refuse = |message: String| {
        Err(ManifestError::new(
            ManifestErrorType::InvalidOperation,
            message,
        ))
    };
    let table = operation.type_ == OperationType::Projection
        && operation.result.as_ref().is_some_and(|result| {
            matches!(result.class, ResultClass::BoundedList | ResultClass::Page)
        });
    let Some(lists) = &operation.lists else {
        if table {
            return refuse(format!(
                "{operation_name} answers a list of rows and states no `lists` key. \
                 State the result fields that name one row."
            ));
        }
        return Ok(());
    };
    if let Some(model) = &lists.model
        && !manifest.models.contains_key(model)
    {
        return refuse(format!(
            "{operation_name} lists records of {model}, which the package does not declare"
        ));
    }
    let fields = operation
        .result
        .as_ref()
        .map_or(&[][..], |result| &result.fields[..]);
    if lists.key_field.is_empty() {
        return refuse(format!(
            "{operation_name} states a `lists` key with no field"
        ));
    }
    for key in &lists.key_field {
        if !fields.iter().any(|field| &field.path == key) {
            return refuse(format!(
                "{operation_name} keys its rows on {key}, which is not a field of its result"
            ));
        }
    }
    if let Some(display_field) = &lists.display_field {
        if !table {
            return refuse(format!(
                "{operation_name} declares a display field outside a list query"
            ));
        }
        if !fields.iter().any(|field| field.path == *display_field) {
            return refuse(format!(
                "{operation_name} display field {display_field} must name a field of its result"
            ));
        }
    }
    Ok(())
}
