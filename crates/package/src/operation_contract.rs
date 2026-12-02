//! Compiled input and refusal declarations for a package operation.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use wamn_scalar::SqlValueType;

use crate::manifest::{
    ContractFieldDeclaration, CountLimitDeclaration, CursorDirection, FieldReference, FieldText,
    FilterDefault, OperationErrorDetailKey, Revision, SortKey, TieBreakerDeclaration,
};
use crate::schema::FilterMatch;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDeclaration {
    #[serde(flatten)]
    pub scalar_inputs: BTreeMap<String, ScalarInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<ContractFieldDeclaration>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writable_fields: Option<Vec<WritableInput>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_owned_fields: Option<ServerOwnedInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filters: Option<Vec<FilterInput>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchInput>,
    #[serde(
        default,
        deserialize_with = "deserialize_query_sort",
        skip_serializing_if = "Option::is_none"
    )]
    pub sort: Option<QuerySort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pagination: Option<PaginationInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<PageLimitInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<ChangesInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation_order: Option<[String; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_limit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<IdempotencyInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_body_bytes: Option<RawBodyInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub envelope: Option<CountInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<CountInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_semantics: Option<String>,
}

fn deserialize_query_sort<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<QuerySort>, D::Error> {
    QuerySort::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScalarInput {
    #[serde(rename = "type")]
    pub ty: String,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Revision::is_absent")]
    pub revision: Revision,
    #[serde(flatten)]
    pub text: FieldText,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WritableInput {
    pub field: String,
    pub path: String,
    #[serde(rename = "type")]
    pub ty: SqlValueType,
    pub omitted: Omitted,
    pub explicit_null: ExplicitNull,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<FieldReference>,
    #[serde(flatten)]
    pub text: FieldText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Omitted {
    InvalidInput,
    PostgresDefault,
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExplicitNull {
    Accepted,
    InvalidInput,
}

impl ExplicitNull {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::InvalidInput => "invalid_input",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerOwnedInput {
    pub fields: Vec<String>,
    pub if_supplied: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterInput {
    pub field: String,
    #[serde(rename = "type")]
    pub ty: SqlValueType,
    pub binding: FilterBinding,
    #[serde(
        rename = "match",
        default,
        skip_serializing_if = "FilterMatch::is_exact"
    )]
    pub match_mode: FilterMatch,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<FilterDefault>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    #[serde(flatten)]
    pub text: FieldText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterBinding {
    #[serde(rename = "json_array")]
    List,
    #[serde(rename = "json_range")]
    Range,
    #[serde(rename = "json_boolean")]
    Boolean,
}

impl From<FilterMatch> for FilterBinding {
    fn from(mode: FilterMatch) -> Self {
        match mode {
            FilterMatch::Exact | FilterMatch::Contains | FilterMatch::Prefix => Self::List,
            FilterMatch::Range => Self::Range,
            FilterMatch::IsNull => Self::Boolean,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchInput {
    pub fields: Vec<String>,
    pub binding: String,
}

/// A query has an explicit null sort when it uses only the default order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum QuerySort {
    Declared(SortInput),
    DefaultOrder(()),
}

impl QuerySort {
    pub fn declared(&self) -> Option<&SortInput> {
        match self {
            Self::Declared(sort) => Some(sort),
            Self::DefaultOrder(()) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortInput {
    pub fields: Vec<String>,
    pub directions: Vec<CursorDirection>,
    pub max_fields: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaginationInput {
    #[serde(rename = "type")]
    pub type_: String,
    pub cursor: PageCursorInput,
    pub default_sort: SortKey,
    pub tie_breaker: TieBreakerDeclaration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageCursorInput {
    pub version: u8,
    pub payload: String,
    pub encoding: String,
    pub opaque: bool,
    pub invalid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageLimitInput {
    pub default: u32,
    pub minimum: u32,
    pub maximum: u32,
    pub invalid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesInput {
    pub cursor: ChangesCursorInput,
    pub limit: PageLimitInput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesCursorInput {
    pub encoding: String,
    pub opaque: bool,
    pub invalid: String,
    pub expired: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdempotencyInput {
    pub over: String,
    pub payload: String,
    pub changed: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawBodyInput {
    pub maximum: u32,
    pub owner: String,
    pub refusal: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountInput {
    #[serde(flatten)]
    pub limit: CountLimitDeclaration,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorContract {
    pub closed: bool,
    pub cases: Vec<ErrorCase>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorCase {
    pub literal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<ErrorOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub constraint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automatic: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub detail: ErrorDetail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ErrorOrigin {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorDetail {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required: Vec<OperationErrorDetailKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional: Vec<OperationErrorDetailKey>,
    pub types: BTreeMap<OperationErrorDetailKey, SqlValueType>,
}
