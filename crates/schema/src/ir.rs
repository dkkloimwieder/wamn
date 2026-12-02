//! Normalized schema IR derived from PostgreSQL migrations.
//!
//! Frozen transport literals: `wit/wamn-postgres/package.wit`.
//! That contract returns the violated constraint or index name for SQLSTATE
//! 23505/23503/23514, so supported names are explicit authored IR, never
//! PostgreSQL-generated names.

use std::fmt;
use wamn_scalar::SqlValueType;

use serde::{Deserialize, Serialize};

/// A normalized application catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogIr {
    /// Foreign keys from unselected relations into selected tables.
    #[serde(default, skip_serializing_if = "<[Constraint]>::is_empty")]
    referencing_constraints: Box<[Constraint]>,
    tables: Box<[Table]>,
    #[serde(default, skip_serializing_if = "<[View]>::is_empty")]
    views: Box<[View]>,
}

impl CatalogIr {
    /// Normalize tables and every unordered collection below them.
    pub fn new(mut tables: Vec<Table>) -> Self {
        for table in &mut tables {
            table.normalize();
        }
        tables.sort();
        Self {
            referencing_constraints: Box::default(),
            tables: tables.into_boxed_slice(),
            views: Box::default(),
        }
    }

    /// Attach views in canonical order, preserving each view's column order.
    #[must_use]
    pub fn with_views(mut self, mut views: Vec<View>) -> Self {
        views.sort();
        self.views = views.into_boxed_slice();
        self
    }

    /// Attach inbound foreign key facts without reading unrelated column types.
    #[must_use]
    pub fn with_referencing_constraints(mut self, mut constraints: Vec<Constraint>) -> Self {
        constraints.sort();
        self.referencing_constraints = constraints.into_boxed_slice();
        self
    }

    /// Foreign keys on unselected relations that can refuse a selected delete.
    pub fn referencing_constraints(&self) -> &[Constraint] {
        &self.referencing_constraints
    }

    /// Ordinary application tables, ordered by schema and table name.
    pub fn tables(&self) -> &[Table] {
        &self.tables
    }

    /// Find the first table with the given schema and name.
    pub fn table(&self, schema: &str, name: &str) -> Option<&Table> {
        self.tables
            .iter()
            .find(|table| table.schema() == schema && table.name() == name)
    }

    /// Application views, ordered by schema and name.
    pub fn views(&self) -> &[View] {
        &self.views
    }

    /// Find the first view with the given schema and name.
    pub fn view(&self, schema: &str, name: &str) -> Option<&View> {
        self.views
            .iter()
            .find(|view| view.schema() == schema && view.name() == name)
    }

    /// Serialize the complete normalized IR as stable compact JSON.
    pub fn canonical_json_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("the schema IR always serializes")
    }
}

/// One authored view, with columns and transitive base tables.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct View {
    schema: Box<str>,
    name: Box<str>,
    columns: Box<[ViewColumn]>,
    base_tables: Box<[ViewBaseTable]>,
    #[serde(default, skip_serializing_if = "str::is_empty")]
    definition: Box<str>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    has_set_returning_functions: bool,
}

impl View {
    /// Construct a view with columns in declaration order and sorted base tables.
    pub fn new(
        schema: impl Into<Box<str>>,
        name: impl Into<Box<str>>,
        columns: Vec<ViewColumn>,
        mut base_tables: Vec<ViewBaseTable>,
    ) -> Self {
        base_tables.sort();
        base_tables.dedup();
        Self {
            schema: schema.into(),
            name: name.into(),
            columns: columns.into_boxed_slice(),
            base_tables: base_tables.into_boxed_slice(),
            definition: Box::default(),
            has_set_returning_functions: false,
        }
    }

    /// PostgreSQL schema name.
    pub fn schema(&self) -> &str {
        &self.schema
    }

    /// Unqualified view name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Columns in declaration order, without inferred nullability.
    pub fn columns(&self) -> &[ViewColumn] {
        &self.columns
    }

    /// Transitive base tables, ordered by schema and name.
    pub fn base_tables(&self) -> &[ViewBaseTable] {
        &self.base_tables
    }

    /// Attach the server's printed definition and target function metadata.
    #[must_use]
    pub fn with_definition(
        mut self,
        definition: String,
        has_set_returning_functions: bool,
    ) -> Self {
        self.definition = definition.into();
        self.has_set_returning_functions = has_set_returning_functions;
        self
    }

    /// The definition from `pg_get_viewdef`.
    pub fn definition(&self) -> &str {
        &self.definition
    }

    /// Whether a target expression can return several rows.
    pub const fn has_set_returning_functions(&self) -> bool {
        self.has_set_returning_functions
    }
}

/// One view column with its PostgreSQL type mapped to the transport vocabulary.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ViewColumn {
    name: Box<str>,
    #[serde(rename = "type")]
    ty: SqlValueType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<ViewColumnOrigin>,
}

impl ViewColumn {
    /// Construct one view column without nullability metadata.
    pub fn new(name: impl Into<Box<str>>, column_type: SqlValueType) -> Self {
        Self {
            name: name.into(),
            ty: column_type,
            origin: None,
        }
    }

    /// Column name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Frozen `wamn:postgres` transport type.
    pub const fn column_type(&self) -> SqlValueType {
        self.ty
    }

    /// Attach the plain base column reported by PostgreSQL's statement description.
    #[must_use]
    pub fn with_origin(mut self, origin: ViewColumnOrigin) -> Self {
        self.origin = Some(origin);
        self
    }

    /// Plain base column, absent for a computed expression.
    pub fn origin(&self) -> Option<&ViewColumnOrigin> {
        self.origin.as_ref()
    }
}

/// The base column of a plain view column.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ViewColumnOrigin {
    pub schema: String,
    pub table: String,
    pub column: String,
}

/// A schema-qualified base table of a view.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ViewBaseTable {
    schema: Box<str>,
    name: Box<str>,
}

impl ViewBaseTable {
    /// Construct a base table reference.
    pub fn new(schema: impl Into<Box<str>>, name: impl Into<Box<str>>) -> Self {
        Self {
            schema: schema.into(),
            name: name.into(),
        }
    }

    /// PostgreSQL schema name.
    pub fn schema(&self) -> &str {
        &self.schema
    }

    /// Unqualified table name.
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// One ordinary application table.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Table {
    schema: Box<str>,
    name: Box<str>,
    columns: Box<[Column]>,
    constraints: Box<[Constraint]>,
    indexes: Box<[Index]>,
    /// Omitted when empty, so a table that declares no exclusion constraint
    /// keeps the canonical bytes it had before this field existed.
    #[serde(default, skip_serializing_if = "<[Exclusion]>::is_empty")]
    exclusions: Box<[Exclusion]>,
}

impl Table {
    /// Construct one table; [`CatalogIr::new`] applies canonical ordering.
    pub fn new(
        schema: impl Into<Box<str>>,
        name: impl Into<Box<str>>,
        columns: Vec<Column>,
        constraints: Vec<Constraint>,
        indexes: Vec<Index>,
    ) -> Self {
        Self {
            schema: schema.into(),
            name: name.into(),
            columns: columns.into_boxed_slice(),
            constraints: constraints.into_boxed_slice(),
            indexes: indexes.into_boxed_slice(),
            exclusions: Box::default(),
        }
    }

    /// Attach this table's exclusion constraints.
    #[must_use]
    pub fn with_exclusions(mut self, exclusions: Vec<Exclusion>) -> Self {
        self.exclusions = exclusions.into_boxed_slice();
        self
    }

    /// PostgreSQL schema name.
    pub fn schema(&self) -> &str {
        &self.schema
    }

    /// Unqualified table name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Columns ordered by name.
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// Constraints in canonical structural order.
    pub fn constraints(&self) -> &[Constraint] {
        &self.constraints
    }

    /// Ordinary indexes in canonical structural order.
    pub fn indexes(&self) -> &[Index] {
        &self.indexes
    }

    /// Exclusion constraints in canonical structural order.
    pub fn exclusions(&self) -> &[Exclusion] {
        &self.exclusions
    }

    fn normalize(&mut self) {
        self.columns.sort();
        self.constraints.sort();
        self.indexes.sort();
        self.exclusions.sort();
    }
}

/// One supported table column.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Column {
    name: Box<str>,
    #[serde(rename = "type")]
    ty: SqlValueType,
    nullable: bool,
    default: Option<Box<str>>,
    generation: Option<ColumnGeneration>,
}

impl Column {
    /// Construct one supported column.
    pub fn new(
        name: impl Into<Box<str>>,
        column_type: SqlValueType,
        nullable: bool,
        default: Option<Box<str>>,
        generation: Option<ColumnGeneration>,
    ) -> Self {
        Self {
            name: name.into(),
            ty: column_type,
            nullable,
            default,
            generation,
        }
    }

    /// Column name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Frozen `wamn:postgres` transport type.
    pub const fn column_type(&self) -> SqlValueType {
        self.ty
    }

    /// Whether SQL `NULL` is admitted for this column.
    pub const fn nullable(&self) -> bool {
        self.nullable
    }

    /// Default expression as returned by PostgreSQL's `pg_get_expr`.
    pub fn default(&self) -> Option<&str> {
        self.default.as_deref()
    }

    /// Server-generated property, if any.
    pub fn generation(&self) -> Option<&ColumnGeneration> {
        self.generation.as_ref()
    }
}

/// A PostgreSQL server-generated column property.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ColumnGeneration {
    Identity { mode: IdentityMode },
    Stored { expression: Box<str> },
}

impl ColumnGeneration {
    /// Construct a stored generated expression.
    pub fn stored(expression: impl Into<Box<str>>) -> Self {
        Self::Stored {
            expression: expression.into(),
        }
    }
}

/// PostgreSQL identity generation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityMode {
    Always,
    ByDefault,
}

/// A table constraint with its required authored name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Constraint {
    name: Box<str>,
    #[serde(flatten)]
    type_: ConstraintType,
}

/// Semantic constraint shape, excluding its authored name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConstraintType {
    PrimaryKey {
        columns: Box<[Box<str>]>,
    },
    Unique {
        columns: Box<[Box<str>]>,
    },
    ForeignKey {
        columns: Box<[ForeignKeyColumn]>,
        referenced_schema: Box<str>,
        referenced_table: Box<str>,
        on_update: ForeignKeyAction,
        on_delete: ForeignKeyAction,
    },
    Check {
        expression: Box<str>,
    },
}

impl Constraint {
    /// Construct a primary-key constraint.
    pub fn primary_key(
        name: impl Into<Box<str>>,
        columns: impl IntoIterator<Item = impl Into<Box<str>>>,
    ) -> Result<Self, IrError> {
        Self::new(
            name,
            "constraint",
            ConstraintType::PrimaryKey {
                columns: boxed_strings(columns),
            },
        )
    }

    /// Construct a unique constraint.
    pub fn unique(
        name: impl Into<Box<str>>,
        columns: impl IntoIterator<Item = impl Into<Box<str>>>,
    ) -> Result<Self, IrError> {
        Self::new(
            name,
            "constraint",
            ConstraintType::Unique {
                columns: boxed_strings(columns),
            },
        )
    }

    /// Construct a foreign-key constraint.
    pub fn foreign_key(
        name: impl Into<Box<str>>,
        columns: Vec<ForeignKeyColumn>,
        referenced_schema: impl Into<Box<str>>,
        referenced_table: impl Into<Box<str>>,
        on_update: ForeignKeyAction,
        on_delete: ForeignKeyAction,
    ) -> Result<Self, IrError> {
        Self::new(
            name,
            "constraint",
            ConstraintType::ForeignKey {
                columns: columns.into_boxed_slice(),
                referenced_schema: referenced_schema.into(),
                referenced_table: referenced_table.into(),
                on_update,
                on_delete,
            },
        )
    }

    /// Construct a check constraint from its normalized expression.
    pub fn check(
        name: impl Into<Box<str>>,
        expression: impl Into<Box<str>>,
    ) -> Result<Self, IrError> {
        Self::new(
            name,
            "constraint",
            ConstraintType::Check {
                expression: expression.into(),
            },
        )
    }

    /// Explicit authored name used by runtime violation errors.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Semantic constraint shape.
    pub const fn constraint_type(&self) -> &ConstraintType {
        &self.type_
    }

    fn new(
        name: impl Into<Box<str>>,
        object: &'static str,
        type_: ConstraintType,
    ) -> Result<Self, IrError> {
        let name = nonempty_name(name, object)?;
        Ok(Self { name, type_ })
    }
}

use wamn_package::schema::ForeignKeyColumn;

/// PostgreSQL foreign-key action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForeignKeyAction {
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

/// One `EXCLUDE` constraint with its required authored name.
///
/// Each exclusion key pairs a column or expression with an operator.
/// The `wamn:postgres` contract reports SQLSTATE 23505, 23503, and 23514 as
/// [`Constraint`] violations and 23P01 as an exclusion violation.
/// Each violation names the constraint that refused the operation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Exclusion {
    name: Box<str>,
    access_method: ExclusionAccessMethod,
    keys: Box<[ExclusionKey]>,
    /// Every column the constraint depends on, including the columns an
    /// expression key reads, sorted and deduplicated.
    ///
    /// PostgreSQL records these as auto dependencies of the constraint and of
    /// its index -- the same dependency that blocks `DROP COLUMN` -- so the set
    /// is read from the catalog and never parsed out of the expression text.
    columns: Box<[Box<str>]>,
}

impl Exclusion {
    /// Construct one exclusion constraint. Key order is semantic and preserved;
    /// the dependency columns are a set, so they are sorted and deduplicated.
    pub fn new(
        name: impl Into<Box<str>>,
        access_method: ExclusionAccessMethod,
        keys: Vec<ExclusionKey>,
        columns: impl IntoIterator<Item = impl Into<Box<str>>>,
    ) -> Result<Self, IrError> {
        let mut columns = boxed_strings(columns).into_vec();
        columns.sort();
        columns.dedup();
        Ok(Self {
            name: nonempty_name(name, "exclusion constraint")?,
            access_method,
            keys: keys.into_boxed_slice(),
            columns: columns.into_boxed_slice(),
        })
    }

    /// Explicit authored name PostgreSQL reports on a 23P01 violation.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Index access method resolving the key operators.
    pub const fn access_method(&self) -> ExclusionAccessMethod {
        self.access_method
    }

    /// Compared keys in the order the constraint declares them.
    pub fn keys(&self) -> &[ExclusionKey] {
        &self.keys
    }

    /// Every column a write must touch to be capable of violating this
    /// constraint, expression-referenced columns included.
    pub fn columns(&self) -> &[Box<str>] {
        &self.columns
    }
}

/// Index access method backing an exclusion constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExclusionAccessMethod {
    Gist,
}

/// One key of an exclusion constraint: what is compared, and with which operator.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ExclusionKey {
    #[serde(flatten)]
    element: ExclusionElement,
    operator: Box<str>,
}

impl ExclusionKey {
    /// Construct one compared key.
    pub fn new(element: ExclusionElement, operator: impl Into<Box<str>>) -> Self {
        Self {
            element,
            operator: operator.into(),
        }
    }

    /// Compared side of this key.
    pub const fn element(&self) -> &ExclusionElement {
        &self.element
    }

    /// Bare PostgreSQL operator name, such as `=` or `&&`.
    pub fn operator(&self) -> &str {
        &self.operator
    }
}

/// The compared side of one exclusion key.
///
/// A range non-overlap invariant needs an expression key, because the frozen
/// column vocabulary has no range type: the author writes
/// `tstzrange(starts_at, ends_at) WITH &&` over two `timestamptz` columns.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "element", rename_all = "snake_case")]
pub enum ExclusionElement {
    Column { name: Box<str> },
    Expression { expression: Box<str> },
}

impl ExclusionElement {
    /// A plain column key.
    pub fn column(name: impl Into<Box<str>>) -> Self {
        Self::Column { name: name.into() }
    }

    /// An expression key, carried as the server renders it.
    pub fn expression(expression: impl Into<Box<str>>) -> Self {
        Self::Expression {
            expression: expression.into(),
        }
    }
}

/// One non-constraint-backed btree index.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Index {
    name: Box<str>,
    columns: Box<[IndexColumn]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unique_predicate: Option<Box<str>>,
}

impl Index {
    /// Construct an index. Key order is semantic and is preserved.
    pub fn new(name: impl Into<Box<str>>, columns: Vec<IndexColumn>) -> Result<Self, IrError> {
        Ok(Self {
            name: nonempty_name(name, "index")?,
            columns: columns.into_boxed_slice(),
            unique_predicate: None,
        })
    }

    /// Limit a unique index to the rows selected by the server-rendered predicate.
    #[must_use]
    pub fn with_unique_predicate(mut self, predicate: impl Into<Box<str>>) -> Self {
        self.unique_predicate = Some(predicate.into());
        self
    }

    /// The predicate as PostgreSQL renders it for a partial unique index.
    pub fn unique_predicate(&self) -> Option<&str> {
        self.unique_predicate.as_deref()
    }

    /// Explicit authored name used by runtime uniqueness errors.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn columns(&self) -> &[IndexColumn] {
        &self.columns
    }
}

/// One named column key in an ordinary index.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct IndexColumn {
    name: Box<str>,
    direction: IndexDirection,
}

impl IndexColumn {
    pub fn new(name: impl Into<Box<str>>, direction: IndexDirection) -> Self {
        Self {
            name: name.into(),
            direction,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn direction(&self) -> IndexDirection {
        self.direction
    }
}

/// Key direction for an ordinary btree index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexDirection {
    Asc,
    Desc,
}

/// Stable class of IR construction refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrErrorType {
    EmptyName,
    UnsupportedType,
}

/// Typed IR construction refusal with the offending PostgreSQL input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrError {
    type_: IrErrorType,
    input: Box<str>,
}

impl IrError {
    /// Stable refusal class.
    pub const fn error_type(&self) -> IrErrorType {
        self.type_
    }

    /// PostgreSQL input, or the object class whose name was empty.
    pub fn input(&self) -> &str {
        &self.input
    }
}

impl fmt::Display for IrError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.type_ {
            IrErrorType::EmptyName => write!(formatter, "{} name must not be empty", self.input),
            IrErrorType::UnsupportedType => {
                write!(formatter, "unsupported PostgreSQL type `{}`", self.input)
            }
        }
    }
}

impl std::error::Error for IrError {}

/// Map a PostgreSQL catalog type spelling to the frozen transport vocabulary.
pub fn postgres_type(postgres_name: &str) -> Result<SqlValueType, IrError> {
    wamn_scalar::postgres_type(postgres_name).ok_or_else(|| IrError {
        type_: IrErrorType::UnsupportedType,
        input: postgres_name.into(),
    })
}

fn boxed_strings(values: impl IntoIterator<Item = impl Into<Box<str>>>) -> Box<[Box<str>]> {
    values
        .into_iter()
        .map(Into::into)
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

fn nonempty_name(name: impl Into<Box<str>>, object: &'static str) -> Result<Box<str>, IrError> {
    let name = name.into();
    if name.is_empty() {
        return Err(IrError {
            type_: IrErrorType::EmptyName,
            input: object.into(),
        });
    }
    Ok(name)
}

/// Name an authored object from columns in table-definition order.
pub fn authored_object_name(table: &str, columns: &[String], suffix: &str) -> String {
    if columns.is_empty() {
        format!("{table}_{suffix}")
    } else {
        format!("{table}_{}_{suffix}", columns.join("_"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_without_views_keeps_canonical_bytes() {
        let bytes = br#"{"tables":[{"schema":"app","name":"item","columns":[{"name":"id","type":"int64","nullable":false,"default":null,"generation":null}],"constraints":[],"indexes":[]}]}"#;
        let catalog = CatalogIr::new(vec![Table::new(
            "app",
            "item",
            vec![Column::new("id", SqlValueType::Int64, false, None, None)],
            Vec::new(),
            Vec::new(),
        )]);
        assert_eq!(catalog.canonical_json_bytes(), bytes);
    }
}
