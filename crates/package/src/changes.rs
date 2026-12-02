//! Validated catalog facts for changes on authored queries.

use serde::{Deserialize, Serialize};

use crate::schema::ForeignKeyColumn;

/// A schema-qualified table that a changes read uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangesTable {
    pub schema: String,
    pub table: String,
}

/// How a non-root table maps its changes to root keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangesDirection {
    ReferencesRoot,
    ReferencedByLink,
}

/// One link, including the base column used for indexed lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangesLink {
    pub table: ChangesTable,
    pub linking_column: String,
    pub direction: ChangesDirection,
    pub foreign_key_table: ChangesTable,
    pub foreign_key_columns: Vec<ForeignKeyColumn>,
}

/// The build's compact input to authored changes statement generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangesSource {
    pub root: ChangesTable,
    pub read_set: Vec<ChangesTable>,
    pub join_path: Vec<ChangesLink>,
}
