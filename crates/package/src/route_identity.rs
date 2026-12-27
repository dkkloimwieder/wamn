//! How a package operation names its token, its route path and its route
//! attachment. Generation derives the routes of an application package with
//! these, and the host routes of the control contract use the same functions.

/// The sealed operation token `<package>:<model>/<action>@<version>`. The
/// package, model and action are written in kebab case.
pub fn operation_token(
    package: &crate::PackageName,
    version: &crate::package_version::PackageVersion,
    local: &crate::local_operation::LocalOperation,
) -> Result<
    crate::registered_operation::RegisteredOperation,
    crate::registered_operation::ParseRegisteredOperationError,
> {
    operation_token_from_wit_name(&package.wit_name(), version, local)
}

/// Build a sealed operation token from a package name in WIT's kebab case.
pub fn operation_token_from_wit_name(
    package: &str,
    version: &crate::package_version::PackageVersion,
    local: &crate::local_operation::LocalOperation,
) -> Result<
    crate::registered_operation::RegisteredOperation,
    crate::registered_operation::ParseRegisteredOperationError,
> {
    let (module, action) = local
        .as_str()
        .split_once('.')
        .expect("a parsed local operation has one separator");
    format!(
        "{package}:{}/{}@{version}",
        module.replace('_', "-"),
        action.replace('_', "-")
    )
    .try_into()
}

/// A sealed operation id split at its last `@` into its reference and its
/// version, or `None` when the id carries no version.
fn split_sealed_operation(sealed: &str) -> Option<(&str, &str)> {
    sealed.rsplit_once('@')
}

/// The reference of a sealed operation id: the id without its `@version`.
pub fn sealed_operation_reference(sealed: &str) -> &str {
    split_sealed_operation(sealed).map_or(sealed, |(reference, _)| reference)
}

/// The compiler's description of one operation in the compiled package document.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationDescription {
    pub operation: OperationContract,
    #[serde(default)]
    pub input: crate::operation_contract::InputDeclaration,
    #[serde(default)]
    pub result: Option<crate::manifest::CustomOperationResultDeclaration>,
    #[serde(default)]
    pub errors: crate::operation_contract::ErrorContract,
}

/// Build facts for one exported operation. Each consumer borrows this view.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationContract {
    pub operation: crate::registered_operation::RegisteredOperation,
    #[serde(rename = "type")]
    pub type_: crate::OperationType,
    pub visibility: crate::manifest::OperationVisibility,
    #[serde(default)]
    pub statements: Vec<StatementDescription>,
    #[serde(default)]
    pub lists: Option<crate::manifest::ListDeclaration>,
    #[serde(default)]
    pub result: Option<crate::manifest::ResultClass>,
    /// Physical tables reached by declared SQL. Absent when dependencies are incomplete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_tables: Option<Vec<crate::changes::ChangesTable>>,
    #[serde(default)]
    pub relations:
        Vec<crate::manifest::StaticSqlRelationDeclaration<crate::canonical_name::CanonicalName>>,
    #[serde(default)]
    pub record: Option<RecordContract>,
    /// The request field where the caller supplies the idempotency key.
    #[serde(
        default,
        deserialize_with = "deserialize_idempotency_path",
        skip_serializing_if = "Option::is_none"
    )]
    pub idempotency_path: Option<crate::canonical_name::CanonicalName>,
}

fn deserialize_idempotency_path<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<crate::canonical_name::CanonicalName>, D::Error> {
    let path: Option<crate::canonical_name::CanonicalName> =
        serde::Deserialize::deserialize(deserializer)?;
    if path
        .as_ref()
        .is_some_and(|path| !crate::manifest::is_idempotency_key_path(path.as_str()))
    {
        return Err(serde::de::Error::custom("invalid idempotency key path"));
    }
    Ok(path)
}

/// The revision column used by an operation that works on a model record.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordContract {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision_field: Option<crate::canonical_name::CanonicalName>,
}

/// The described database interface of one statement.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatementDescription {
    pub name: String,
    pub path: String,
    pub binds: Vec<StatementValue>,
    pub columns: Vec<StatementValue>,
}

/// A parameter or selected column, in database order.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatementValue {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: wamn_scalar::SqlValueType,
    pub nullable: bool,
}
