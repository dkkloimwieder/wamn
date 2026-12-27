use wamn_scalar::SqlValueType;
mod adapter;
mod authored_changes;
mod client_fields;
mod component;
mod data;
mod numbering;
mod operations;
pub(crate) mod publication;
mod routes;
mod rust;
mod rust_source;
mod typed_exports;
pub(crate) mod validation;
mod wit;
use operations::{emit_custom_operation, emit_model};
use validation::{authored_sql_map, validate};

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use wamn_package::record_history::history_table_name;
use wamn_schema::ir::{
    CatalogIr, Column, Constraint, ConstraintType, Exclusion, ForeignKeyAction, Table,
};

use crate::sql;
use crate::sql_analysis::contains_schema_qualified_reference;
use wamn_component_policy::PackageManifest;
use wamn_package::manifest::{
    AccessOperationErrorLiteral, CrudAction, CursorDirection, CustomOperationDeclaration,
    DeleteMode, ModelDeclaration, OperationDeclaration, OperationErrorDetailDeclaration,
    RecordHistoryColumn, SortKey, StaticSqlFetch, TombstoneColumn,
};
use wamn_package::manifest::{
    ManifestError as GenerateError, ManifestErrorType as GenerateErrorType,
};

const CURSOR_VERSION: u8 = 1;
/// Default page size and accepted page range.
const PAGE_LIMIT: PageLimit = PageLimit {
    default: 100,
    minimum: 1,
    maximum: 100,
};

struct PageLimit {
    default: u32,
    minimum: u32,
    maximum: u32,
}

/// Insert the row and return it, including any database-generated key.
const CREATE_STATEMENT: &str = "create";
/// The SQL statement that reads changes.
const CHANGES_STATEMENT: &str = "changes";

/// One package-owned authored SQL source supplied without filesystem access.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AuthoredSql<'a> {
    path: &'a str,
    bytes: &'a [u8],
}

impl<'a> AuthoredSql<'a> {
    /// Pair a package-relative path with its exact source bytes.
    pub const fn new(path: &'a str, bytes: &'a [u8]) -> Self {
        Self { path, bytes }
    }

    /// Package-relative corpus path.
    pub const fn path(&self) -> &'a str {
        self.path
    }

    /// Exact authored bytes included in the SQL corpus.
    pub const fn bytes(&self) -> &'a [u8] {
        self.bytes
    }
}

/// PostgreSQL statement descriptions keyed by corpus path.
#[derive(Debug, Clone, Default)]
pub(crate) struct StatementTransactionality {
    pub(crate) described: BTreeMap<String, crate::describe::DescribedStatement>,
}

/// The catalog, authored SQL, statement descriptions, and output paths.
#[derive(Debug)]
pub(crate) struct GenerationInput<'catalog, 'a> {
    catalog: &'catalog CatalogIr,
    authored_sql: &'a [AuthoredSql<'a>],
    transactional: &'a StatementTransactionality,
    wit: Option<&'a crate::authored_wit::Sources>,
    paths: OutputPaths<'a>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OutputPaths<'a> {
    generated: &'a Path,
    authored: &'a Path,
}

impl<'catalog, 'a> GenerationInput<'catalog, 'a> {
    /// Construct a generation input from exact in-memory artifacts.
    pub fn new(
        catalog: &'catalog CatalogIr,
        authored_sql: &'a [AuthoredSql<'a>],
        transactional: &'a StatementTransactionality,
    ) -> Self {
        Self {
            catalog,
            authored_sql,
            transactional,
            wit: None,
            paths: OutputPaths {
                generated: Path::new("generated"),
                authored: Path::new(""),
            },
        }
    }

    /// Locate generated files and authored SQL in the output package.
    pub const fn with_output_paths(mut self, generated: &'a Path, authored: &'a Path) -> Self {
        self.paths = OutputPaths {
            generated,
            authored,
        };
        self
    }

    pub(crate) const fn with_authored_wit(mut self, wit: &'a crate::authored_wit::Sources) -> Self {
        self.wit = Some(wit);
        self
    }
}

/// One generated package-relative artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GeneratedFile {
    path: Box<str>,
    bytes: Box<[u8]>,
}

impl GeneratedFile {
    /// One generated artifact. Sibling modules emit their own files; the
    /// fields stay private so a path and its bytes are always set together.
    ///
    pub(crate) fn new(path: Box<str>, bytes: Box<[u8]>) -> Self {
        Self { path, bytes }
    }

    /// Package-relative artifact path.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Exact deterministic artifact bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

use wamn_package::OperationDescription;

/// Generated package files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GeneratedPackage {
    files: Box<[GeneratedFile]>,
    operations: BTreeMap<wamn_package::local_operation::LocalOperation, OperationDescription>,
}

impl GeneratedPackage {
    pub(crate) fn take_operations(
        &mut self,
    ) -> BTreeMap<wamn_package::local_operation::LocalOperation, OperationDescription> {
        std::mem::take(&mut self.operations)
    }
    /// Artifacts ordered by package-relative path.
    pub fn files(&self) -> &[GeneratedFile] {
        &self.files
    }
}

/// Pins belong to the package. A component can call an import from any export.
fn validate_base_transactions(
    manifest: &PackageManifest,
    bases: &[PackageManifest],
) -> Result<(), GenerateError> {
    let Some((name, _)) = manifest
        .custom_operations
        .iter()
        .find(|(_, op)| op.requires_transaction_for_sql() && !op.begins_host_transaction())
    else {
        return Ok(());
    };
    let invalid = |detail| GenerateError::new(GenerateErrorType::InvalidOperation, detail);
    for pin in manifest.base_dependencies.values() {
        let base = bases
            .iter()
            .find(|base| base.package.id == pin.package && base.package.version == pin.version)
            .ok_or_else(|| {
                invalid(format!(
                    "{name} needs the compiled manifest of {} at {}",
                    pin.package, pin.version
                ))
            })?;
        let declared = wamn_package::manifest::validate_operation_vocabulary(base)?;
        for local in &pin.operations {
            if !declared.contains(local) {
                return Err(invalid(format!(
                    "{} does not declare pinned operation {local}",
                    pin.package
                )));
            }
            // Generated operations always use SQL, including reads.
            if base
                .custom_operations
                .get(local)
                .is_none_or(|op| !op.declares_no_sql())
            {
                return Err(invalid(format!(
                    "{name} must declare transaction = explicit_per_input because pinned operation {}.{local} uses SQL or a host transaction",
                    pin.package
                )));
            }
        }
    }
    Ok(())
}

/// Resolve the inherited and derived facts that the compiled manifest carries.
pub(crate) fn derive_model(
    catalog: &CatalogIr,
    manifest: &mut PackageManifest,
    authored_sql: &[AuthoredSql<'_>],
    bases: &[PackageManifest],
) -> Result<(), GenerateError> {
    manifest.refuse_authored_stamps()?;
    wamn_package::manifest::validate_operation_vocabulary(manifest)?;
    validate_base_transactions(manifest, bases)?;
    crate::inheritance::inherit_model_fields(manifest, bases)?;
    validation::validate_authored_sources(manifest, authored_sql)?;
    let mut relations = BTreeMap::new();
    for (name, operation) in &manifest.custom_operations {
        if operation.statements.is_empty() {
            continue;
        }
        relations.insert(
            name.clone(),
            validation::derive_relations(catalog, manifest, authored_sql, name, operation)?,
        );
    }
    let mut changes_sources = BTreeMap::new();
    for (name, operation) in &manifest.custom_operations {
        if let Some(source) =
            crate::changes::derive(catalog, manifest, authored_sql, name, operation)?
        {
            changes_sources.insert(name.clone(), source);
        }
    }
    for (name, derived) in relations {
        manifest
            .custom_operations
            .get_mut(&name)
            .expect("declared operation")
            .relations = derived;
    }
    for (name, source) in changes_sources {
        manifest
            .custom_operations
            .get_mut(&name)
            .expect("declared operation")
            .changes_source = Some(source);
    }
    complete_enum_fields(catalog, manifest)?;
    manifest.validate()?;
    Ok(())
}

#[derive(Debug)]
pub(crate) struct SqlCorpus<'a> {
    validation: validation::ValidatedManifest<'a>,
    pub(crate) statements: BTreeMap<String, Vec<u8>>,
    model_paths:
        BTreeMap<wamn_package::manifest::source_name::SourceName, BTreeMap<String, Vec<String>>>,
    authored_changes: BTreeMap<
        wamn_package::local_operation::LocalOperation,
        authored_changes::PreparedChanges<'a>,
    >,
}

pub(crate) fn sql_corpus<'a>(
    input: &GenerationInput<'a, '_>,
    manifest: &'a PackageManifest,
) -> Result<SqlCorpus<'a>, GenerateError> {
    let validation = validate(input, manifest)?;
    let mut statements = authored_sql_map(input.authored_sql)?;
    let mut model_paths = BTreeMap::new();
    for (name, model) in &manifest.models {
        let validated = &validation.models[name];
        let mut operations = BTreeMap::new();
        for (action, operation) in &validated.operations {
            operations.insert(
                action.as_str().to_owned(),
                operations::emit_operation_sql(
                    &mut statements,
                    name,
                    validated,
                    *action,
                    operation,
                    model,
                )?,
            );
        }
        model_paths.insert(name.clone(), operations);
    }
    let mut authored_changes = BTreeMap::new();
    for (name, operation) in &manifest.custom_operations {
        if let Some(prepared) =
            authored_changes::prepare_sql(&mut statements, input.catalog, name, operation)?
        {
            authored_changes.insert(name.clone(), prepared);
        }
    }
    Ok(SqlCorpus {
        validation,
        statements,
        model_paths,
        authored_changes,
    })
}

#[derive(Debug)]
struct GenerationContext<'a> {
    paths: OutputPaths<'a>,
    corpus: &'a SqlCorpus<'a>,
    transactional: &'a StatementTransactionality,
    catalog: &'a CatalogIr,
    manifest: &'a PackageManifest,
}

pub(crate) fn generate_described(
    input: &GenerationInput<'_, '_>,
    manifest: &PackageManifest,
    corpus: &SqlCorpus<'_>,
) -> Result<GeneratedPackage, GenerateError> {
    let mut files = BTreeMap::<String, Vec<u8>>::new();
    let context = GenerationContext {
        paths: input.paths,
        corpus,
        transactional: input.transactional,
        catalog: input.catalog,
        manifest,
    };
    for (path, bytes) in &corpus.statements {
        if path.starts_with("generated/") {
            insert_bytes(&mut files, path, bytes.clone())?;
        }
    }
    let mut operations = BTreeMap::new();

    for (model_name, model) in &manifest.models {
        emit_model(
            &mut files,
            &mut operations,
            &context,
            &corpus.model_paths[model_name],
            model_name,
            model,
            &corpus.validation.models[model_name],
        )?;
    }
    for (operation_name, operation) in &manifest.custom_operations {
        let compiled = operations::compile_custom(
            operation_name,
            operation,
            corpus.authored_changes.get(operation_name),
            input
                .wit
                .map_or(&[], |wit| wit.nested_options(operation_name)),
        )?;
        emit_custom_operation(
            &mut files,
            &mut operations,
            &context,
            operation_name,
            compiled,
        )?;
    }
    data::emit_package_data(&mut files, manifest, &corpus.validation.sequence_patterns)?;
    component::emit_package_component(&mut files, manifest)?;
    publication::emit_package_publication(&mut files, manifest, &operations)?;
    let operations = operations
        .into_iter()
        .map(|(name, operation)| (name, operation.description))
        .collect();

    let files = files
        .into_iter()
        .map(|(path, bytes)| GeneratedFile::new(path.into_boxed_str(), bytes.into_boxed_slice()))
        .collect::<Vec<_>>()
        .into_boxed_slice();

    Ok(GeneratedPackage { files, operations })
}

/// The schema and history table name of each logged model.
///
/// A history table stays out of the catalog. Generation recognizes it by the
/// history suffix, and its columns are [`wamn_package::record_history::HISTORY_COLUMNS`].
pub(crate) fn logged_history_tables(
    manifest: &PackageManifest,
) -> impl Iterator<Item = (&str, String)> {
    manifest
        .models
        .values()
        .filter(|model| model.log_retention().is_some())
        .map(|model| {
            (
                model.schema.as_str(),
                history_table_name(model.table.as_str()),
            )
        })
}

/// The `from` literal for the constraint a custom operation maps, whether the
/// database enforces it as a [`Constraint`] or as an exclusion constraint.
fn custom_operation_constraint_origin(
    catalog: &CatalogIr,
    operation: &CustomOperationDeclaration,
    name: &str,
) -> Option<AccessOperationErrorLiteral> {
    for relation in &operation.relations {
        if !relation
            .constraints
            .iter()
            .any(|constraint| constraint == name)
        {
            continue;
        }
        let table = catalog.table(relation.schema.as_str(), relation.table.as_str())?;
        if let Some(code) = table_constraint_origin(table, name) {
            return Some(code);
        }
    }
    None
}

fn table_constraint_origin(table: &Table, name: &str) -> Option<AccessOperationErrorLiteral> {
    if let Some(constraint) = table
        .constraints()
        .iter()
        .find(|constraint| constraint.name() == name)
    {
        return Some(constraint_error_code(constraint.constraint_type()));
    }
    table
        .exclusions()
        .iter()
        .any(|exclusion| exclusion.name() == name)
        .then_some(AccessOperationErrorLiteral::ExclusionViolation)
}

fn query_variants<'a>(
    operation: &'a OperationDeclaration,
    default_sort: &'a SortKey,
) -> Vec<(&'a str, CursorDirection)> {
    if let Some(authored) = &operation.authored_sql {
        return authored
            .variants
            .iter()
            .map(|variant| (variant.field.as_str(), variant.direction))
            .collect();
    }
    operation.sort.as_ref().map_or_else(
        || vec![(default_sort.field.as_str(), default_sort.direction)],
        |sort| {
            sort.fields
                .iter()
                .flat_map(|field| {
                    sort.directions
                        .iter()
                        .map(move |direction| (field.as_str(), *direction))
                })
                .collect()
        },
    )
}

fn constraint_error_code(type_: &ConstraintType) -> AccessOperationErrorLiteral {
    match type_ {
        ConstraintType::PrimaryKey { .. } | ConstraintType::Unique { .. } => {
            AccessOperationErrorLiteral::UniqueViolation
        }
        ConstraintType::ForeignKey { .. } => AccessOperationErrorLiteral::ForeignKeyViolation,
        ConstraintType::Check { .. } => AccessOperationErrorLiteral::CheckViolation,
    }
}

/// The input path of one field this operation writes, as its input states it.
fn writable_path(action: CrudAction, field: &str) -> String {
    if action == CrudAction::Update {
        format!("change.{field}")
    } else {
        field.to_owned()
    }
}

/// The input path that a refusal of this constraint names, or none.
///
/// A constraint over one column that the operation writes guards that field,
/// so its refusal names the field as the input states it. A constraint over
/// several columns, a CHECK constraint, or a column the caller does not write
/// names none.
fn constraint_field(
    constraint: &Constraint,
    action: CrudAction,
    operation: &OperationDeclaration,
) -> Option<String> {
    let column = match constraint.constraint_type() {
        ConstraintType::PrimaryKey { columns } | ConstraintType::Unique { columns } => {
            match &**columns {
                [column] => &**column,
                _ => return None,
            }
        }
        ConstraintType::ForeignKey { columns, .. } => match &**columns {
            [column] => column.column(),
            _ => return None,
        },
        ConstraintType::Check { .. } => return None,
    };
    operation
        .writable_fields
        .iter()
        .any(|field| field == column)
        .then(|| writable_path(action, column))
}

fn operation_error_details(
    catalog: &CatalogIr,
    table: &Table,
    action: CrudAction,
    operation: &OperationDeclaration,
    model: &ModelDeclaration,
) -> BTreeMap<AccessOperationErrorLiteral, OperationErrorDetailDeclaration> {
    use wamn_package::manifest::AccessOperationErrorLiteral as Code;

    let mut codes = BTreeSet::from([
        Code::InvalidInput,
        Code::Retry,
        Code::Timeout,
        Code::PermissionDenied,
        Code::InternalError,
    ]);
    if matches!(
        action,
        CrudAction::Get | CrudAction::Update | CrudAction::Delete
    ) {
        codes.insert(Code::NotFound);
    }
    if matches!(action, CrudAction::Update | CrudAction::Delete) {
        codes.insert(Code::ConcurrencyConflict);
    }
    if action == CrudAction::Create {
        codes.insert(Code::IdempotencyConflict);
    }
    if action == CrudAction::Query && model.changes_enabled() {
        codes.insert(Code::CursorExpired);
    }
    codes.extend(
        operation_constraints(catalog, table, action, operation, model)
            .into_iter()
            .map(|constraint| constraint_error_code(constraint.constraint_type())),
    );
    if !operation_exclusions(table, action, operation).is_empty() {
        codes.insert(Code::ExclusionViolation);
    }
    codes
        .into_iter()
        .map(|code| {
            (
                code,
                wamn_package::manifest::access_operation_error_detail(action, code),
            )
        })
        .collect()
}

/// Constraints the operation can violate.
///
/// An INSERT or an UPDATE can violate a constraint OF ITS OWN TABLE. A hard
/// DELETE cannot: removing a row breaks no primary key, unique key, CHECK
/// constraint, or outbound foreign key that the row itself carries. What it breaks is an
/// INBOUND foreign key, held by another table whose row still references this
/// one, and PostgreSQL names THAT constraint in its 23503.
///
/// A tombstone is an UPDATE of its two marker columns, so it runs through the
/// same filter every other update runs through. It writes no referenced
/// column, so no inbound key fires.
///
/// Stamp principal keys guard values that the platform supplies. Their
/// violations surface as internal errors.
///
/// This set predicts CONSTRAINTS only. A trigger guard, such as the immutable
/// row guards in `deploy/sql`, refuses a write without any constraint, and no
/// constraint set of any shape predicts that refusal.
fn operation_constraints<'a>(
    catalog: &'a CatalogIr,
    table: &'a Table,
    action: CrudAction,
    operation: &OperationDeclaration,
    model: &ModelDeclaration,
) -> Vec<&'a Constraint> {
    if action == CrudAction::Delete {
        return match model.delete_mode {
            Some(DeleteMode::Hard) => inbound_foreign_keys(catalog, table),
            Some(DeleteMode::Tombstone) => {
                let marker = TombstoneColumn::ALL.map(|column| column.as_str().to_owned());
                table
                    .constraints()
                    .iter()
                    .filter(|constraint| stamp_principal_key_column(constraint).is_none())
                    .filter(|constraint| update_can_violate(constraint.constraint_type(), &marker))
                    .collect()
            }
            None => Vec::new(),
        };
    }
    if !matches!(action, CrudAction::Create | CrudAction::Update) {
        return Vec::new();
    }
    table
        .constraints()
        .iter()
        .filter(|constraint| stamp_principal_key_column(constraint).is_none())
        .filter(|constraint| {
            action != CrudAction::Update
                || update_can_violate(constraint.constraint_type(), &operation.writable_fields)
        })
        // The typed export refuses a value shorter than its minimum first, so the
        // CHECK that guards it is never the answer.
        .filter(|constraint| !guards_min_length(constraint, model))
        .collect()
}

fn stamp_principal_key_column(constraint: &Constraint) -> Option<&str> {
    let ConstraintType::ForeignKey {
        columns,
        referenced_schema,
        referenced_table,
        on_delete: ForeignKeyAction::Restrict,
        ..
    } = constraint.constraint_type()
    else {
        return None;
    };
    let [column] = columns.as_ref() else {
        return None;
    };
    let name = column.column();
    (referenced_schema.as_ref() == "platform"
        && referenced_table.as_ref() == "user"
        && column.referenced_column() == "id"
        && matches!(name, "created_by" | "updated_by" | "deleted_by"))
    .then_some(name)
}

/// The CHECK expression that guards a minimum length, as PostgreSQL prints it.
fn min_length_check(field: &str, minimum: u32) -> String {
    format!("(char_length(btrim({field})) >= {minimum})")
}

/// Whether a constraint is the CHECK of a minimum length the model declares.
fn guards_min_length(constraint: &Constraint, model: &ModelDeclaration) -> bool {
    matches!(constraint.constraint_type(), ConstraintType::Check { expression }
    if model.min_lengths.iter().any(|(field, minimum)| {
        guards_length(expression, field, *minimum)
    }))
}

/// Every foreign key in the catalog that references this relation and can
/// refuse a delete.
///
/// A key whose `on_delete` removes or clears the referencing row cannot refuse,
/// so it is not a constraint the caller ever sees.
fn inbound_foreign_keys<'a>(catalog: &'a CatalogIr, table: &'a Table) -> Vec<&'a Constraint> {
    catalog
        .tables()
        .iter()
        .flat_map(Table::constraints)
        .chain(catalog.referencing_constraints())
        .filter(|constraint| stamp_principal_key_column(constraint).is_none())
        .filter(|constraint| match constraint.constraint_type() {
            ConstraintType::ForeignKey {
                referenced_schema,
                referenced_table,
                on_delete,
                ..
            } => {
                referenced_schema.as_ref() == table.schema()
                    && referenced_table.as_ref() == table.name()
                    && matches!(
                        on_delete,
                        ForeignKeyAction::NoAction | ForeignKeyAction::Restrict
                    )
            }
            _ => false,
        })
        .collect()
}

/// Exclusions the operation can violate.
///
/// An INSERT can always collide with a row already stored. An UPDATE can only
/// collide when it writes a column the constraint depends on -- including a
/// column an expression key reads, which PostgreSQL records as a dependency and
/// [`Exclusion::columns`] carries. A DELETE never can: removing a row cannot
/// create an overlap.
fn operation_exclusions<'a>(
    table: &'a Table,
    action: CrudAction,
    operation: &OperationDeclaration,
) -> Vec<&'a Exclusion> {
    if !matches!(action, CrudAction::Create | CrudAction::Update) {
        return Vec::new();
    }
    table
        .exclusions()
        .iter()
        .filter(|exclusion| {
            action != CrudAction::Update
                || exclusion.columns().iter().any(|column| {
                    operation
                        .writable_fields
                        .iter()
                        .any(|field| field.as_str() == column.as_ref())
                })
        })
        .collect()
}

fn update_can_violate(type_: &ConstraintType, writable_fields: &[String]) -> bool {
    match type_ {
        // Opaque CHECK expressions expose no structural field set to intersect.
        ConstraintType::Check { .. } => false,
        ConstraintType::PrimaryKey { columns } | ConstraintType::Unique { columns } => {
            columns.iter().any(|column| {
                writable_fields
                    .iter()
                    .any(|field| field.as_str() == column.as_ref())
            })
        }
        ConstraintType::ForeignKey { columns, .. } => columns.iter().any(|column| {
            writable_fields
                .iter()
                .any(|field| field.as_str() == column.column())
        }),
    }
}

#[derive(Debug)]
struct WamnApi {
    mutation_constraints: Vec<MutationConstraintNames>,
    operation_rows: Vec<RustRow>,
    accessors: Vec<WamnAccessor>,
}

#[derive(Debug)]
struct MutationConstraintNames {
    unique: ConstraintNameSlice,
    foreign_key: ConstraintNameSlice,
    check: ConstraintNameSlice,
    exclusion: ConstraintNameSlice,
}

#[derive(Debug)]
struct ConstraintNameSlice {
    constant: String,
    names: Vec<String>,
}

#[derive(Debug, Clone)]
struct RustRow {
    name: String,
    fields: Vec<RustMember>,
}

#[derive(Debug, Clone)]
struct RustMember {
    name: String,
    statement_type: SqlValueType,
    nullable: bool,
}

#[derive(Debug, Clone)]
struct AccessorBind {
    parameter: String,
    nullable: bool,
    statement_type: SqlValueType,
}

#[derive(Debug)]
struct WamnAccessor {
    name: String,
    operation: CrudAction,
    statement_constant: String,
    sql_path: String,
    row: String,
    fetch: AccessorFetch,
    binds: Vec<AccessorBind>,
}

#[derive(Debug)]
struct StaticSqlAccessor {
    name: String,
    statement_constant: String,
    row: String,
    fetch: StaticSqlFetch,
    binds: Vec<AccessorBind>,
}

type StatementContract = wamn_package::StatementDescription;

pub(crate) type StatementValueContract = wamn_package::StatementValue;

#[derive(Debug, Clone, Copy)]
enum AccessorFetch {
    Optional,
    /// Every row: a query's page and the row past it.
    All,
    One,
}

fn relation<'a>(catalog: &'a CatalogIr, model: &ModelDeclaration) -> Option<&'a Table> {
    catalog.table(model.schema.as_str(), model.table.as_str())
}

/// Give each model the value set of every text column whose CHECK has the form
/// `col IN ('a', ...)`, unless the manifest states a list for that column.
///
/// The compiled manifest carries the effective sets. A list on the parsed
/// model can match or narrow the CHECK set. Generation refuses a wider list.
fn complete_enum_fields(
    catalog: &CatalogIr,
    manifest: &mut PackageManifest,
) -> Result<(), GenerateError> {
    for (name, model) in &mut manifest.models {
        if let Some(table) = relation(catalog, model) {
            model.enum_fields = model_enum_fields(name, model, table)?;
        }
    }
    Ok(())
}

/// Read text value sets from the model table's CHECK constraints and parsed model.
///
/// A CHECK that references a text column and contains a string literal must
/// take the form `col IN ('a', ...)` or its PostgreSQL `ANY` equivalent.
/// A list on the parsed model can match or narrow the CHECK's value set.
fn model_enum_fields(
    model_name: &wamn_package::manifest::source_name::SourceName,
    model: &ModelDeclaration,
    table: &Table,
) -> Result<BTreeMap<String, Vec<String>>, GenerateError> {
    use pg_query::{NodeRef, protobuf::a_const::Val};

    let mut values = BTreeMap::new();
    for constraint in table.constraints() {
        let ConstraintType::Check { expression } = constraint.constraint_type() else {
            continue;
        };
        let parsed = parse_check(expression).ok_or_else(|| {
            GenerateError::for_object(
                GenerateErrorType::InvalidModel,
                format!("cannot parse {model_name} CHECK {}", constraint.name()),
                format!("{}.{}.{}", table.schema(), table.name(), constraint.name()),
            )
        })?;
        let nodes = crate::sql_analysis::nodes(&parsed);
        let refers_to_text = nodes.iter().any(|node| match node {
            NodeRef::ColumnRef(reference) => reference
                .fields
                .last()
                .and_then(node_string)
                .and_then(|field| column(table, field))
                .is_some_and(|column| column.column_type() == SqlValueType::Text),
            _ => false,
        });
        let has_string = nodes.iter().any(|node| {
            matches!(node, NodeRef::AConst(value) if matches!(value.val, Some(Val::Sval(_))))
        });
        if !refers_to_text || !has_string {
            continue;
        }
        let (field, set) = check_expression(parsed)
            .and_then(check_value_set)
            .filter(|(field, _)| {
                column(table, field).is_some_and(|column| column.column_type() == SqlValueType::Text)
            })
            .ok_or_else(|| {
                GenerateError::for_object(
                    GenerateErrorType::InvalidModel,
                    format!(
                        "{model_name} CHECK {} carries a quoted value but is not of the form col IN ('a', ...) on one text column: {expression}",
                        constraint.name()
                    ),
                    format!("{}.{}.{}", table.schema(), table.name(), constraint.name()),
                )
            })?;
        if values.insert(field.clone(), set).is_some() {
            return Err(GenerateError::for_object(
                GenerateErrorType::InvalidModel,
                format!(
                    "{model_name}.{field} has more than one value-set CHECK; {} is the second",
                    constraint.name()
                ),
                format!("{}.{}.{}", table.schema(), table.name(), constraint.name()),
            ));
        }
    }
    for (field, declared) in &model.enum_fields {
        if let Some(derived) = values.get(field) {
            let derived_set = derived.iter().collect::<BTreeSet<_>>();
            let declared_set = declared.iter().collect::<BTreeSet<_>>();
            if !declared_set.is_subset(&derived_set) {
                return Err(GenerateError::new(
                    GenerateErrorType::InvalidModel,
                    format!(
                        "{model_name}.{field} enum_fields names a value that its CHECK refuses; a declared list narrows the CHECK and never widens it"
                    ),
                ));
            }
        }
        values.insert(field.clone(), declared.clone());
    }
    Ok(values)
}

/// Parse a CHECK as an expression, without matching PostgreSQL's printed SQL.
fn parse_check(expression: &str) -> Option<pg_query::ParseResult> {
    pg_query::parse(
        &format!("SELECT 1 WHERE {expression}"),
        pg_query::ParserOptions::DEFAULT,
    )
    .ok()
}

fn check_expression(parsed: pg_query::ParseResult) -> Option<pg_query::NodeEnum> {
    let pg_query::NodeEnum::SelectStmt(statement) =
        parsed.protobuf.stmts.into_iter().next()?.stmt?.node?
    else {
        return None;
    };
    statement.where_clause?.node
}

fn node_string(node: &pg_query::protobuf::Node) -> Option<&str> {
    match node.node.as_ref()? {
        pg_query::NodeEnum::String(value) => Some(&value.sval),
        _ => None,
    }
}

/// The selected column and literal text values of an IN or ANY expression.
fn check_value_set(expression: pg_query::NodeEnum) -> Option<(String, Vec<String>)> {
    use pg_query::{NodeEnum, protobuf::AExprKind, protobuf::a_const::Val};
    let NodeEnum::AExpr(expression) = expression else {
        return None;
    };
    if expression.kind != AExprKind::AexprOpAny as i32
        && expression.kind != AExprKind::AexprIn as i32
    {
        return None;
    }
    if expression.name.first().and_then(node_string) != Some("=") {
        return None;
    }
    let NodeEnum::ColumnRef(column) = expression.lexpr?.node? else {
        return None;
    };
    let [field] = column.fields.as_slice() else {
        return None;
    };
    let field = node_string(field)?.to_owned();
    let elements = match expression.rexpr?.node? {
        NodeEnum::AArrayExpr(array) => array.elements,
        NodeEnum::List(list) => list.items,
        _ => return None,
    };
    let values = elements
        .into_iter()
        .map(|node| {
            let expression = match node.node? {
                NodeEnum::TypeCast(cast) => {
                    if cast.type_name?.names.last().and_then(node_string) != Some("text") {
                        return None;
                    }
                    cast.arg?.node?
                }
                expression => expression,
            };
            let NodeEnum::AConst(value) = expression else {
                return None;
            };
            let Val::Sval(value) = value.val? else {
                return None;
            };
            Some(value.sval)
        })
        .collect::<Option<Vec<_>>>()?;
    Some((field, values))
}

fn is_builtin_function(name: &[pg_query::protobuf::Node], function: &str) -> bool {
    match name {
        [name] => node_string(name) == Some(function),
        [schema, name] => {
            node_string(schema) == Some("pg_catalog") && node_string(name) == Some(function)
        }
        _ => false,
    }
}

fn guards_length(expression: &str, field: &str, minimum: u32) -> bool {
    use pg_query::{NodeEnum, protobuf::a_const::Val};
    let Some(NodeEnum::AExpr(expression)) = parse_check(expression).and_then(check_expression)
    else {
        return false;
    };
    if expression.name.first().and_then(node_string) != Some(">=") {
        return false;
    }
    let Some(NodeEnum::FuncCall(length)) = expression.lexpr.and_then(|node| node.node) else {
        return false;
    };
    if !is_builtin_function(&length.funcname, "char_length") {
        return false;
    }
    let [arg] = length.args.as_slice() else {
        return false;
    };
    let Some(NodeEnum::FuncCall(trim)) = &arg.node else {
        return false;
    };
    if !is_builtin_function(&trim.funcname, "btrim") {
        return false;
    }
    let [arg] = trim.args.as_slice() else {
        return false;
    };
    // PostgreSQL prints the cast from varchar to text in the CHECK expression.
    let argument = match &arg.node {
        Some(NodeEnum::TypeCast(cast))
            if cast.type_name.as_ref().is_some_and(|ty| {
                matches!(ty.names.as_slice(), [name] if node_string(name) == Some("text"))
                    && ty.typmods.is_empty()
                    && ty.array_bounds.is_empty()
            }) =>
        {
            cast.arg.as_ref().and_then(|arg| arg.node.as_ref())
        }
        argument => argument.as_ref(),
    };
    let Some(NodeEnum::ColumnRef(column)) = argument else {
        return false;
    };
    if column.fields.len() != 1 || column.fields.first().and_then(node_string) != Some(field) {
        return false;
    }
    let Some(NodeEnum::AConst(value)) = expression.rexpr.and_then(|node| node.node) else {
        return false;
    };
    match value.val {
        Some(Val::Ival(value)) => u32::try_from(value.ival).ok() == Some(minimum),
        Some(Val::Fval(value)) => value.fval.parse::<u32>().ok() == Some(minimum),
        _ => false,
    }
}

fn column<'a>(table: &'a Table, name: &str) -> Option<&'a Column> {
    table.columns().iter().find(|column| column.name() == name)
}

/// Declared server-owned fields, then every reserved record-history and
/// tombstone column.
///
/// Validation refuses an unselected reserved-name column on an owned relation.
/// On an overlay, the base declaration selects every reserved-name base column.
/// A tombstone marker is set by the delete statement, so no caller writes it.
fn server_owned_fields<'a>(model: &'a ModelDeclaration, table: &'a Table) -> Vec<&'a str> {
    let mut fields = model
        .server_owned_fields
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    if crate::key::database_generated(table) && !fields.contains(&"id") {
        fields.push("id");
    }
    let reserved_names = RecordHistoryColumn::ALL
        .map(RecordHistoryColumn::as_str)
        .into_iter()
        .chain(TombstoneColumn::ALL.map(TombstoneColumn::as_str));
    for reserved in reserved_names {
        if column(table, reserved).is_some() && !fields.contains(&reserved) {
            fields.push(reserved);
        }
    }
    fields
}

fn insert_json_line(
    files: &mut BTreeMap<String, Vec<u8>>,
    path: &str,
    value: &impl Serialize,
) -> Result<(), GenerateError> {
    let mut bytes = serde_json::to_vec(value).expect("generated JSON values always serialize");
    bytes.push(b'\n');
    insert_bytes(files, path, bytes)
}

pub(crate) fn insert_bytes(
    files: &mut BTreeMap<String, Vec<u8>>,
    path: &str,
    bytes: Vec<u8>,
) -> Result<(), GenerateError> {
    if files.insert(path.to_owned(), bytes).is_some() {
        Err(GenerateError::for_path(
            GenerateErrorType::DuplicatePath,
            "generated artifact path is repeated",
            path,
        ))
    } else {
        Ok(())
    }
}

/// A create cannot omit a NOT NULL column that has no default, because
/// nothing would fill it. Its input contract states `omitted: invalid_input`,
/// and its typed export refuses the omission on that path.
fn omission_refused(column: &Column) -> bool {
    !column.nullable() && column.default().is_none() && column.generation().is_none()
}

#[cfg(test)]
mod tests {
    use super::{
        CatalogIr, Column, Constraint, ForeignKeyAction, GenerationInput,
        StatementTransactionality, Table, derive_model, generate_described, model_enum_fields,
        sql_corpus,
    };
    use wamn_package::manifest::ManifestErrorType as GenerateErrorType;
    use wamn_package::manifest::ModelDeclaration;
    use wamn_package::schema::ForeignKeyColumn;
    use wamn_scalar::SqlValueType;

    #[test]
    fn a_minimum_length_check_requires_builtin_functions() {
        for (expression, accepted) in [
            ("char_length(btrim(id)) >= 1", true),
            (
                "pg_catalog.char_length(pg_catalog.btrim((id)::text)) >= 1",
                true,
            ),
            ("char_length(app.btrim(id)) >= 1", false),
            ("app.char_length(btrim(id)) >= 1", false),
        ] {
            assert_eq!(
                super::guards_length(expression, "id", 1),
                accepted,
                "{expression}"
            );
        }
    }

    #[test]
    fn handler_without_transaction_checks_only_pinned_operations() {
        use serde_json::json;
        use wamn_component_policy::PackageManifest;

        let base: PackageManifest = serde_json::from_value(json!({
            "package": {"id": "base", "version": "1.0.0"},
            "models": {"record": {
                "schema": "records", "table": "record", "owner": "base",
                "default_sort": {"field": "id", "direction": "ascending"},
                "audit_log": {"columns": [], "retention": "none"},
                "operations": {"get": {"permission": "record.get", "result": "one"}}
            }},
            "custom_operations": {"notice.send": {
                "type": "command", "visibility": "private", "input": {"fields": []},
                "idempotent_by": "stateless", "errors": ["invalid_input", "internal_error"],
                "result": {"class": "one", "fields": [{"path":"id","type":"uuid","nullable":false}]}
            }},
            "connections": {}, "components": {"data": {}}
        }))
        .unwrap();
        let mut overlay: PackageManifest = serde_json::from_value(json!({
            "package": {"id": "overlay", "version": "1.0.0"},
            "base_dependencies": {"base": {
                "package": "base", "version": "1.0.0", "digest": wamn_digest::bytes_sha256(b"base"),
                "operations": ["notice.send"]
            }},
            "custom_operations": {"events.receive": {
                "type": "event_handler", "visibility": "private", "input": {"fields": []},
                "topics": ["base.notice.sent"], "role": "admin"
            }},
            "models": {}, "connections": {}, "components": {"data": {}}
        }))
        .unwrap();
        let catalog = CatalogIr::new(Vec::new());
        let mut bases = [base];
        derive_model(&catalog, &mut overlay, &[], &bases).unwrap();
        let command = bases[0].custom_operations.get_mut("notice.send").unwrap();
        command.transaction = Some(wamn_package::manifest::CommandTransaction::ExplicitPerInput);
        command.automatic_retry = Some(false);
        for pinned in ["notice.send", "record.get"] {
            overlay
                .base_dependencies
                .get_mut("base")
                .unwrap()
                .operations = vec![pinned.parse().unwrap()];
            assert!(derive_model(&catalog, &mut overlay, &[], &bases).is_err());
        }
    }

    #[test]
    fn derivation_inherits_fields_from_the_resolved_base() {
        use wamn_component_policy::PackageManifest;
        use wamn_package::manifest::FieldRole;
        let base: PackageManifest = serde_json::from_value(serde_json::json!({
            "package": {"id": "base", "version": "1.0.0"},
            "models": {"record": {
                "schema": "records", "table": "record", "owner": "base",
                "default_sort": {"field": "created_at", "direction": "ascending"},
                "audit_log": {"columns": ["created_at", "created_by"], "retention": "none"},
                "fields": {"created_by": {"role": "actor"}},
                "operations": {"get": {"permission": "record.get", "result": "one"}}
            }},
            "connections": {}, "components": {"data": {}}
        }))
        .unwrap();
        let authored = serde_json::to_vec(&serde_json::json!({
            "package": {"id": "overlay", "version": "1.0.0"},
            "base_dependencies": {"base": {
                "package": "base", "version": "1.0.0", "digest": (format!("sha256:{}", "a".repeat(64))).parse::<wamn_digest::Digest>().unwrap(),
                "operations": ["record.get"]
            }},
            "models": {"record": {
                "schema": "records", "table": "record", "owner": "base",
                "default_sort": {"field": "created_at", "direction": "ascending"},
                "operations": {"get": {"permission": "record.get", "result": "one"}}
            }},
            "connections": {}, "components": {"data": {}}
        })).unwrap();
        let catalog = CatalogIr::new(vec![Table::new(
            "records",
            "record",
            vec![
                Column::new("id", SqlValueType::Uuid, false, None, None),
                Column::new("created_at", SqlValueType::Timestamptz, false, None, None),
                Column::new("created_by", SqlValueType::Uuid, false, None, None),
            ],
            vec![
                Constraint::primary_key("record_id_pkey", ["id"]).unwrap(),
                Constraint::foreign_key(
                    "record_created_by_fkey",
                    vec![ForeignKeyColumn::new("created_by", "id")],
                    "platform",
                    "user",
                    ForeignKeyAction::NoAction,
                    ForeignKeyAction::Restrict,
                )
                .unwrap(),
            ],
            Vec::new(),
        )]);
        let mut compiled = PackageManifest::parse_authored(&authored).unwrap();
        derive_model(&catalog, &mut compiled, &[], &[base]).unwrap();
        assert_eq!(
            compiled.models["record"].fields["created_by"].role,
            Some(FieldRole::Actor)
        );
        let transactions = StatementTransactionality::default();
        let input = GenerationInput::new(&catalog, &[], &transactions);
        let corpus = sql_corpus(&input, &compiled).unwrap();
        generate_described(&input, &compiled, &corpus).unwrap();

        let mut unresolved = PackageManifest::parse_authored(&authored).unwrap();
        assert_eq!(
            derive_model(&catalog, &mut unresolved, &[], &[])
                .unwrap_err()
                .error_type(),
            GenerateErrorType::InvalidModel
        );
    }

    #[test]
    fn a_quoted_check_of_another_form_refuses_with_its_name() {
        let model: ModelDeclaration = serde_json::from_value(serde_json::json!({
            "schema": "application",
            "table": "widget",
            "owner": "widgets",
            "default_sort": {"field": "status", "direction": "ascending"},
            "operations": {},
        }))
        .expect("model");
        let constraint_name = "widget_status_check";
        for expression in [
            "((status = 'open'::text) OR (status = 'complete'::text))",
            "(status <> 'closed'::bpchar)",
            "(status IN ('closed'::bpchar))",
        ] {
            let table = Table::new(
                "application",
                "widget",
                vec![Column::new("status", SqlValueType::Text, false, None, None)],
                vec![Constraint::check(constraint_name, expression).expect("construct check")],
                Vec::new(),
            );
            let error = model_enum_fields(&"widget".parse().unwrap(), &model, &table)
                .expect_err(expression);
            assert_eq!(error.error_type(), GenerateErrorType::InvalidModel);
            assert!(error.context().contains(constraint_name), "{error}");
        }
    }

    #[test]
    fn a_quoted_numeric_bound_does_not_define_a_value_set() {
        let table = Table::new(
            "inv",
            "inv_trx_line",
            vec![
                Column::new("dst_quantity", SqlValueType::Numeric, false, None, None),
                Column::new("ref", SqlValueType::Text, true, None, None),
            ],
            vec![
                Constraint::check(
                    "inv_trx_line_dst_quantity_check",
                    "((dst_quantity >= (0)::numeric) AND (dst_quantity < 'Infinity'::numeric))",
                )
                .expect("construct check"),
            ],
            Vec::new(),
        );
        let model: ModelDeclaration = serde_json::from_value(serde_json::json!({
            "schema": "inv",
            "table": "inv_trx_line",
            "owner": "wamn_inventory",
            "default_sort": {"field": "dst_quantity", "direction": "ascending"},
            "operations": {},
        }))
        .expect("model");
        let fields = model_enum_fields(&"inv_trx_line".parse().unwrap(), &model, &table)
            .expect("accept numeric check");
        assert!(fields.is_empty());
    }
}

#[cfg(test)]
mod sql_layout_tests;

#[cfg(test)]
#[path = "../tests/internal/codegen_sql_live.rs"]
mod codegen_sql_live;

#[cfg(test)]
#[path = "../tests/internal/generation.rs"]
mod generation_tests;

#[cfg(test)]
#[path = "../tests/internal/numbering.rs"]
mod numbering_tests;

#[cfg(test)]
#[path = "../tests/internal/platform_generation.rs"]
mod platform_generation_tests;

#[cfg(test)]
#[path = "../tests/support/generation.rs"]
mod generation_fixture;
