//! Primary-key facts shared by generated SQL and contracts.

use wamn_scalar::SqlValueType;
use wamn_schema::ir::{ConstraintType, Table};

use wamn_package::manifest::{
    ManifestError as GenerateError, ManifestErrorType as GenerateErrorType,
};

/// The key column of a generated model and the tie-breaker for its queries.
pub(crate) const ID_FIELD: &str = "id";

/// The supported scalar types of a generated model's key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyType {
    Uuid,
    Int32,
    Int64,
    Text,
}

impl KeyType {
    pub(crate) const fn column_type(self) -> SqlValueType {
        match self {
            Self::Uuid => SqlValueType::Uuid,
            Self::Int32 => SqlValueType::Int32,
            Self::Int64 => SqlValueType::Int64,
            Self::Text => SqlValueType::Text,
        }
    }
}

/// Resolve the key from the constraint and its introspected column type.
pub(crate) fn key_type(table: &Table) -> Result<KeyType, GenerateError> {
    let relation = format!("{}.{}", table.schema(), table.name());
    // Generated operations address the one key column as `id`.
    if primary_key(table) != Some(ID_FIELD) {
        return Err(GenerateError::for_object(
            GenerateErrorType::InvalidModel,
            format!("{relation} generated operations require a single-column primary key named id"),
            relation,
        ));
    }
    let column = table
        .columns()
        .iter()
        .find(|column| column.name() == ID_FIELD)
        .ok_or_else(|| {
            GenerateError::for_object(
                GenerateErrorType::UnknownColumn,
                format!("{relation} has no id column"),
                format!("{relation}.id"),
            )
        })?;
    if matches!(
        column.column_type(),
        SqlValueType::Int32 | SqlValueType::Int64
    ) && column.default().is_none()
        && column.generation().is_none()
    {
        return Err(GenerateError::for_object(
            GenerateErrorType::InvalidModel,
            format!(
                "{relation}.id integer key must be GENERATED AS IDENTITY or have a sequence DEFAULT"
            ),
            format!("{relation}.id"),
        ));
    }
    match column.column_type() {
        SqlValueType::Uuid => Ok(KeyType::Uuid),
        SqlValueType::Int32 => Ok(KeyType::Int32),
        SqlValueType::Int64 => Ok(KeyType::Int64),
        SqlValueType::Text => Ok(KeyType::Text),
        ty => Err(GenerateError::for_object(
            GenerateErrorType::InvalidModel,
            format!(
                "{relation}.id has unsupported primary key type {}; generated operations support uuid, int4, int8, or text",
                ty.as_str()
            ),
            format!("{relation}.id"),
        )),
    }
}

/// The model's one-column primary key.
pub(crate) fn primary_key(table: &Table) -> Option<&str> {
    table
        .constraints()
        .iter()
        .find_map(|constraint| match constraint.constraint_type() {
            ConstraintType::PrimaryKey { columns } => match &**columns {
                [column] => Some(&**column),
                _ => None,
            },
            _ => None,
        })
}

/// Whether create omits the integer key and returns the database's value.
pub(crate) fn database_generated(table: &Table) -> bool {
    table.columns().iter().any(|column| {
        column.name() == ID_FIELD
            && matches!(
                column.column_type(),
                SqlValueType::Int32 | SqlValueType::Int64
            )
    })
}
