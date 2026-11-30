//! Manifest, query, and authored SQL validation.

use super::{
    AuthoredSql, BTreeMap, BTreeSet, CatalogIr, Column, Constraint, ConstraintType,
    GenerationInput, Table, column, contains_schema_qualified_reference,
    custom_operation_constraint_origin, logged_history_tables, relation, server_owned_fields,
    stamp_principal_key_column,
};
use crate::key::KeyType;
use crate::materialize::validate_authored_path;
use pg_query::protobuf::KeywordKind;
use wamn_component_policy::PackageManifest;
use wamn_package::manifest::source_name::SourceName;
use wamn_package::manifest::{
    AuthoredSqlDeclaration, CrudAction, CustomOperationDeclaration, DeleteMode, ModelDeclaration,
    OperationDeclaration, PaginationDeclaration, RecordHistoryColumn, ResultClass, SortDeclaration,
    SortKey, TombstoneColumn, rust_identifier,
};
use wamn_package::manifest::{
    ManifestError as GenerateError, ManifestErrorType as GenerateErrorType,
};
use wamn_package::manifest::{PAGE_LIMIT, StaticSqlRelationDeclaration};
use wamn_package::record_history::HISTORY_COLUMNS;
use wamn_package::schema::FilterMatch;
use wamn_scalar::SqlValueType;
use wamn_schema::ir::ViewColumn;

#[derive(Debug)]
pub(crate) struct ValidatedModel<'a> {
    pub name: &'a SourceName,
    pub table: &'a Table,
    pub(crate) key: Option<KeyType>,
    pub revision: Option<&'a Column>,
    pub tombstoned: bool,
    pub(crate) operations: BTreeMap<CrudAction, ValidatedAction<'a>>,
}

impl<'a> ValidatedModel<'a> {
    pub fn column(&self, name: &str) -> Result<&'a Column, GenerateError> {
        validate_field(self.table, self.name, name)
    }

    pub fn key(&self) -> Result<KeyType, GenerateError> {
        self.key.ok_or_else(|| {
            GenerateError::new(
                GenerateErrorType::InvalidModel,
                format!("{} has no operation key", self.name),
            )
        })
    }
}

#[derive(Debug)]
pub(crate) struct ValidatedAction<'a> {
    pub declaration: &'a OperationDeclaration,
    pub revision: Option<&'a Column>,
    pagination: Option<&'a PaginationDeclaration>,
    delete_mode: Option<DeleteMode>,
}

impl<'a> ValidatedAction<'a> {
    pub fn revision(&self) -> Result<&'a Column, GenerateError> {
        self.revision.ok_or_else(|| {
            GenerateError::new(
                GenerateErrorType::InvalidOperation,
                "mutation requires a revision column",
            )
        })
    }

    pub fn delete_mode(&self) -> Result<DeleteMode, GenerateError> {
        self.delete_mode.ok_or_else(|| {
            GenerateError::new(
                GenerateErrorType::InvalidOperation,
                "delete requires a mode",
            )
        })
    }

    pub fn pagination(&self) -> Result<&'a PaginationDeclaration, GenerateError> {
        self.pagination.ok_or_else(|| {
            GenerateError::new(
                GenerateErrorType::InvalidOperation,
                "query requires keyset pagination",
            )
        })
    }
}

pub(super) fn validate<'a>(
    input: &GenerationInput<'a, '_>,
    manifest: &'a PackageManifest,
) -> Result<BTreeMap<SourceName, ValidatedModel<'a>>, GenerateError> {
    let models = manifest
        .models
        .iter()
        .map(|(name, model)| {
            validate_model(input.catalog, manifest, name, model).map(|model| (name.clone(), model))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    super::numbering::validate_numbering(&models, manifest)?;
    for (relation_name, relation) in &manifest.internal_relations {
        if input
            .catalog
            .table(relation.schema.as_str(), relation.table.as_str())
            .is_none()
        {
            return Err(GenerateError::for_object(
                GenerateErrorType::UnknownRelation,
                format!(
                    "CDC-excluded relation {relation_name} references unknown {}.{}",
                    relation.schema, relation.table
                ),
                format!("{}.{}", relation.schema, relation.table),
            ));
        }
    }
    validate_authored_sources(manifest, input.authored_sql)?;
    validate_authored_query_filters(manifest, input.authored_sql)?;
    refuse_generator_owned_queries(input.catalog, manifest, input.authored_sql)?;
    for (operation_name, operation) in &manifest.custom_operations {
        validate_custom_operation_sql(input.catalog, manifest, operation_name, operation)?;
    }
    Ok(models)
}

fn validate_model<'a>(
    catalog: &'a CatalogIr,
    manifest: &PackageManifest,
    model_name: &'a SourceName,
    model: &'a ModelDeclaration,
) -> Result<ValidatedModel<'a>, GenerateError> {
    if let Some(query) = model.operations.get(&CrudAction::Query)
        && query.feed.unwrap_or(true)
    {
        let refuse = |message| GenerateError::new(GenerateErrorType::InvalidModel, message);
        if query.authored_sql.is_some() {
            return Err(refuse(format!(
                "{model_name} authored list SQL cannot carry a feed"
            )));
        }
        if model.log_retention().is_none() {
            return Err(refuse(format!(
                "{model_name} feed needs a history table: declare audit_log.retention other than none"
            )));
        }
    }

    let table = relation(catalog, model).ok_or_else(|| {
        GenerateError::for_object(
            GenerateErrorType::UnknownRelation,
            format!(
                "{model_name} references unknown {}.{}",
                model.schema, model.table
            ),
            format!("{}.{}", model.schema, model.table),
        )
    })?;
    for column in table.columns() {
        let name = column.name();
        if !wamn_package::is_snake_name(name) || rust_identifier(name).is_none() {
            return Err(GenerateError::for_object(
                GenerateErrorType::InvalidIdentity,
                "model column must use a snake_case name with a lossless Rust 2024 spelling",
                format!("{}.{}.{name}", model.schema, model.table),
            ));
        }
        let scanned = pg_query::scan(name).map_err(|error| {
            GenerateError::with_source(
                GenerateErrorType::InvalidIdentity,
                format!(
                    "cannot scan model column {}.{}.{name}",
                    model.schema, model.table
                ),
                error,
            )
        })?;
        if scanned.tokens.iter().any(|token| {
            matches!(
                token.keyword_kind(),
                KeywordKind::ReservedKeyword | KeywordKind::TypeFuncNameKeyword
            )
        }) {
            return Err(GenerateError::for_object(
                GenerateErrorType::InvalidIdentity,
                "model column name requires quotes in PostgreSQL",
                format!("{}.{}.{name}", model.schema, model.table),
            ));
        }
    }
    validate_sort_field(
        table,
        model_name,
        model_name.as_str(),
        &model.default_sort.field,
    )?;
    validate_ownership(manifest, model_name, model, table)?;
    validate_field_sets(manifest, model_name, model, table)?;
    validate_revisions(model_name, model)?;
    let key = if model.operations.is_empty() {
        None
    } else {
        let id = validate_field(table, model_name, "id")?;
        let key = crate::key::key_type(table)?;
        if id.nullable() {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidModel,
                format!("{model_name}.id must be non-null"),
            ));
        }
        Some(key)
    };
    let operations = model
        .operations
        .iter()
        .map(|(action, operation)| {
            validate_operation(model_name, model, table, *action, operation)
                .map(|operation| (*action, operation))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let revision = operations.values().find_map(|operation| operation.revision);
    Ok(ValidatedModel {
        name: model_name,
        table,
        key,
        revision,
        tombstoned: model.delete_mode == Some(DeleteMode::Tombstone),
        operations,
    })
}

fn validate_ownership(
    manifest: &PackageManifest,
    model_name: &SourceName,
    model: &ModelDeclaration,
    table: &Table,
) -> Result<(), GenerateError> {
    let admitted_owners = std::iter::once(&manifest.package.id)
        .chain(
            manifest
                .base_dependencies
                .values()
                .map(|dependency| &dependency.package),
        )
        .collect::<BTreeSet<_>>();
    validate_definition_owner(
        model_name.as_str(),
        "relation",
        &model.owner,
        &admitted_owners,
    )?;
    for (field, owner) in &model.field_owners {
        validate_field(table, model_name, field)?;
        validate_definition_owner(model_name.as_str(), field, owner, &admitted_owners)?;
    }
    for (constraint, owner) in &model.constraint_owners {
        if !table
            .constraints()
            .iter()
            .any(|candidate| candidate.name() == constraint)
            && !table
                .exclusions()
                .iter()
                .any(|candidate| candidate.name() == constraint)
        {
            return Err(GenerateError::for_object(
                GenerateErrorType::InvalidModel,
                format!("{model_name} owns unknown constraint {constraint}"),
                format!("{}.{}.{}", model.schema, model.table, constraint),
            ));
        }
        validate_definition_owner(model_name.as_str(), constraint, owner, &admitted_owners)?;
    }
    Ok(())
}

fn validate_field_sets(
    manifest: &PackageManifest,
    model_name: &SourceName,
    model: &ModelDeclaration,
    table: &Table,
) -> Result<(), GenerateError> {
    let mut seen = BTreeSet::new();
    for field in &model.server_owned_fields {
        if field == "id" && !crate::key::database_generated(table) {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidModel,
                format!("{model_name} lists id in server_owned_fields; id is client-generated"),
            ));
        }
        validate_field(table, model_name, field)?;
        if !seen.insert(field) {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidModel,
                format!("{model_name} repeats server-owned field {field}"),
            ));
        }
    }
    validate_audit_log_columns(manifest, model_name, model, table)?;
    validate_tombstone_columns(manifest, model_name, model, table)?;
    for (field, values) in &model.enum_fields {
        let column = validate_field(table, model_name, field)?;
        if column.column_type() != SqlValueType::Text || values.is_empty() {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidModel,
                format!("{model_name}.{field} enum must be nonempty text"),
            ));
        }
        let unique = values.iter().collect::<BTreeSet<_>>();
        if unique.len() != values.len() || values.iter().any(String::is_empty) {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidModel,
                format!("{model_name}.{field} enum values must be unique and nonempty"),
            ));
        }
    }
    for (field, minimum) in &model.min_lengths {
        let column = validate_field(table, model_name, field)?;
        if column.column_type() != SqlValueType::Text || *minimum == 0 {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidModel,
                format!("{model_name}.{field} minimum length must be at least 1 on a text column"),
            ));
        }
        // The author writes the guard in the migration; generation writes
        // nothing outside `generated/`.
        let expression = super::min_length_check(field, *minimum);
        let guarded = table.constraints().iter().any(|constraint| {
            matches!(constraint.constraint_type(), ConstraintType::Check { expression: found } if super::guards_length(found, field, *minimum))
        });
        if !guarded {
            return Err(GenerateError::for_object(
                GenerateErrorType::InvalidModel,
                format!(
                    "{model_name}.{field} declares minimum length {minimum}; the table needs CHECK {expression}"
                ),
                format!("{}.{}.{field}", model.schema, model.table),
            ));
        }
    }

    Ok(())
}

fn validate_revisions(
    model_name: &SourceName,
    model: &ModelDeclaration,
) -> Result<(), GenerateError> {
    // A get reads its revision from the model, so the model has one revision
    // column, whichever operations name it.
    let revisions = model
        .operations
        .values()
        .filter_map(|operation| operation.revision_field.as_deref())
        .collect::<BTreeSet<_>>();
    if revisions.len() > 1 {
        return Err(GenerateError::new(
            GenerateErrorType::InvalidModel,
            format!("{model_name} operations name more than one revision field"),
        ));
    }
    Ok(())
}

fn validate_definition_owner(
    model: &str,
    definition: &str,
    owner: &wamn_package::PackageName,
    admitted: &BTreeSet<&wamn_package::PackageName>,
) -> Result<(), GenerateError> {
    if admitted.contains(owner) {
        Ok(())
    } else {
        Err(GenerateError::new(
            GenerateErrorType::InvalidModel,
            format!("{model}.{definition} owner {owner} is not the package or a declared base"),
        ))
    }
}

fn validate_operation<'a>(
    model_name: &SourceName,
    model: &ModelDeclaration,
    table: &'a Table,
    action: CrudAction,
    operation: &'a OperationDeclaration,
) -> Result<ValidatedAction<'a>, GenerateError> {
    let context = format!("{model_name}.{}", action.as_str());
    if let Some(display_field) = &operation.display_field {
        if action != CrudAction::Query {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} declares a display field outside a query"),
            ));
        }
        if !table
            .columns()
            .iter()
            .any(|field| field.name() == display_field)
        {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} display field {display_field} must name a field of its result"),
            ));
        }
    }

    let server_owned = server_owned_fields(model, table);
    let mut writable = BTreeSet::new();
    for field in &operation.writable_fields {
        if field == "id" && !crate::key::database_generated(table) {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} lists id in writable_fields; id is the row key"),
            ));
        }
        let column = validate_field(table, model_name, field)?;
        if !writable.insert(field) {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} repeats writable field {field}"),
            ));
        }
        if server_owned.contains(&field.as_str()) || column.generation().is_some() {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} exposes server-owned field {field}"),
            ));
        }
    }
    // A create narrows a writable enum field to some of the values the model
    // declares, and never to none, so a form always offers a choice.
    for (field, values) in &operation.values {
        let declared = model.enum_fields.get(field);
        if action != CrudAction::Create
            || !writable.contains(field)
            || values.is_empty()
            || values.iter().collect::<BTreeSet<_>>().len() != values.len()
            || !declared.is_some_and(|declared| values.iter().all(|value| declared.contains(value)))
        {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!(
                    "{context} values for {field} must be a create's writable enum field, narrowed to distinct values the model declares"
                ),
            ));
        }
    }

    let revision = if let Some(revision_field) = &operation.revision_field {
        let column = validate_field(table, model_name, revision_field)?;
        // An application integer is int32 by default, and int64 is opt-in, so a
        // revision column carries either width.
        if !matches!(
            column.column_type(),
            SqlValueType::Int32 | SqlValueType::Int64
        ) || column.nullable()
        {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} revision field must be a non-null int32 or int64"),
            ));
        }
        if writable.contains(revision_field) {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} revision field cannot be writable"),
            ));
        }
        Some(column)
    } else {
        None
    };

    let mut pagination = None;
    let mut delete_mode = None;
    match action {
        CrudAction::Get => {
            require_result(
                &context,
                operation.result,
                &[ResultClass::One, ResultClass::OptionalOne],
            )?;
            require_read_shape(&context, operation, false)?;
        }
        CrudAction::Query => {
            require_result(&context, operation.result, &[ResultClass::Page])?;
            if !operation.writable_fields.is_empty() {
                return Err(GenerateError::new(
                    GenerateErrorType::InvalidOperation,
                    format!("{context} query cannot declare mutation fields"),
                ));
            }
            pagination = Some(validate_query(model, model_name, table, operation)?);
        }
        CrudAction::Create => {
            require_result(&context, operation.result, &[ResultClass::One])?;
            require_mutation_shape(&context, operation, false)?;
        }
        CrudAction::Update => {
            require_result(&context, operation.result, &[ResultClass::One])?;
            require_mutation_shape(&context, operation, true)?;
        }
        CrudAction::Delete => {
            require_result(&context, operation.result, &[ResultClass::One])?;
            if !operation.writable_fields.is_empty() {
                return Err(GenerateError::new(
                    GenerateErrorType::InvalidOperation,
                    format!("{context} delete cannot declare writable fields"),
                ));
            }
            require_mutation_shape(&context, operation, true)?;
            delete_mode = Some(model.delete_mode.ok_or_else(|| {
                GenerateError::new(
                    GenerateErrorType::InvalidModel,
                    format!("{context} requires a delete mode"),
                )
            })?);
        }
    }
    Ok(ValidatedAction {
        declaration: operation,
        revision,
        pagination,
        delete_mode,
    })
}

fn require_result(
    context: &str,
    actual: ResultClass,
    expected: &[ResultClass],
) -> Result<(), GenerateError> {
    if expected.contains(&actual) {
        Ok(())
    } else {
        Err(GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!("{context} has an incompatible result class"),
        ))
    }
}

fn require_read_shape(
    context: &str,
    operation: &OperationDeclaration,
    allow_query_fields: bool,
) -> Result<(), GenerateError> {
    if !operation.writable_fields.is_empty()
        || (!allow_query_fields
            && (!operation.filters.is_empty()
                || operation.search.is_some()
                || operation.sort.is_some()
                || operation.pagination.is_some()
                || operation.limit.is_some()))
        || operation.authored_sql.is_some()
    {
        return Err(GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!("{context} carries fields outside its operation shape"),
        ));
    }
    Ok(())
}

fn require_mutation_shape(
    context: &str,
    operation: &OperationDeclaration,
    revision_required: bool,
) -> Result<(), GenerateError> {
    if operation.authored_sql.is_some()
        || !operation.filters.is_empty()
        || operation.search.is_some()
        || operation.sort.is_some()
        || operation.pagination.is_some()
        || operation.limit.is_some()
        || revision_required != operation.revision_field.is_some()
        || (!revision_required && operation.writable_fields.is_empty())
        || (revision_required
            && context.ends_with(".update")
            && operation.writable_fields.is_empty())
    {
        return Err(GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!("{context} carries fields outside its mutation shape"),
        ));
    }
    Ok(())
}

fn require_column(
    type_: GenerateErrorType,
    context: &str,
    table: &Table,
    name: &str,
    ty: SqlValueType,
) -> Result<(), GenerateError> {
    let valid =
        column(table, name).is_some_and(|column| column.column_type() == ty && !column.nullable());
    if valid {
        Ok(())
    } else {
        Err(GenerateError::for_object(
            type_,
            format!("{context} must carry non-null {name} {}", ty.as_str()),
            format!("{}.{}.{name}", table.schema(), table.name()),
        ))
    }
}

/// Refuse a record-history declaration that the relation cannot carry.
///
/// Every selected column exists as a non-null `timestamptz` time or `uuid`
/// actor. Each selected actor references `platform."user" (id)`. Every
/// reserved-name column is selected, except a base column under
/// an overlay, which the relation owner's declaration selects. A relation that
/// keeps a log has a primary key, because each entry keys the row by it.
fn validate_audit_log_columns(
    manifest: &PackageManifest,
    model_name: &wamn_package::manifest::source_name::SourceName,
    model: &ModelDeclaration,
    table: &Table,
) -> Result<(), GenerateError> {
    let context = format!("{model_name} audit_log");
    let selected = model
        .audit_log
        .as_ref()
        .map_or(&[][..], |audit_log| audit_log.columns.as_slice());
    for selection in selected {
        let ty = match selection {
            RecordHistoryColumn::CreatedAt | RecordHistoryColumn::UpdatedAt => {
                SqlValueType::Timestamptz
            }
            RecordHistoryColumn::CreatedBy | RecordHistoryColumn::UpdatedBy => SqlValueType::Uuid,
        };
        require_column(
            GenerateErrorType::InvalidModel,
            &context,
            table,
            selection.as_str(),
            ty,
        )?;
        if ty == SqlValueType::Uuid {
            require_stamp_principal_key(&context, table, selection.as_str())?;
        }
    }
    for reserved in RecordHistoryColumn::ALL {
        let name = reserved.as_str();
        let base_column_under_overlay =
            model.owner != manifest.package.id && model.field_owner(name) != &manifest.package.id;
        if column(table, name).is_some()
            && !selected.contains(&reserved)
            && !base_column_under_overlay
        {
            return Err(GenerateError::for_object(
                GenerateErrorType::InvalidModel,
                format!("{context} must select reserved column {name}"),
                format!("{}.{}.{name}", table.schema(), table.name()),
            ));
        }
    }
    if model.log_retention().is_some()
        && !table.constraints().iter().any(|constraint| {
            matches!(
                constraint.constraint_type(),
                ConstraintType::PrimaryKey { .. }
            )
        })
    {
        return Err(GenerateError::for_object(
            GenerateErrorType::InvalidModel,
            format!("{context} keeps a log, so its relation must have a primary key"),
            format!("{}.{}", table.schema(), table.name()),
        ));
    }
    Ok(())
}

/// Refuse a relation whose tombstone columns disagree with its delete mode.
///
/// A tombstone model carries both reserved columns, and every other model
/// carries neither. An overlay does not own a base column, so the base
/// declaration answers for it.
fn validate_tombstone_columns(
    manifest: &PackageManifest,
    model_name: &wamn_package::manifest::source_name::SourceName,
    model: &ModelDeclaration,
    table: &Table,
) -> Result<(), GenerateError> {
    let context = format!("{model_name} delete_mode");
    if model.delete_mode == Some(DeleteMode::Tombstone) {
        for reserved in TombstoneColumn::ALL {
            let ty = match reserved {
                TombstoneColumn::DeletedAt => SqlValueType::Timestamptz,
                TombstoneColumn::DeletedBy => SqlValueType::Uuid,
            };
            let name = reserved.as_str();
            // A marker is NULL on a live row, so it is the one reserved pair
            // that must be nullable. A record-history stamp always has a value
            // and is refused when it is nullable.
            let valid = column(table, name)
                .is_some_and(|column| column.column_type() == ty && column.nullable());
            if !valid {
                return Err(GenerateError::for_object(
                    GenerateErrorType::InvalidModel,
                    format!("{context} must carry nullable {name} {}", ty.as_str()),
                    format!("{}.{}.{name}", table.schema(), table.name()),
                ));
            }
            if reserved == TombstoneColumn::DeletedBy {
                require_stamp_principal_key(&context, table, name)?;
            }
        }
        return Ok(());
    }
    for reserved in TombstoneColumn::ALL {
        let name = reserved.as_str();
        let base_column_under_overlay =
            model.owner != manifest.package.id && model.field_owner(name) != &manifest.package.id;
        if column(table, name).is_some() && !base_column_under_overlay {
            return Err(GenerateError::for_object(
                GenerateErrorType::InvalidModel,
                format!("{model_name} carries reserved column {name} without a tombstone delete"),
                format!("{}.{}.{name}", table.schema(), table.name()),
            ));
        }
    }
    Ok(())
}

fn require_stamp_principal_key(
    context: &str,
    table: &Table,
    name: &str,
) -> Result<(), GenerateError> {
    if table
        .constraints()
        .iter()
        .any(|constraint| stamp_principal_key_column(constraint) == Some(name))
    {
        return Ok(());
    }
    Err(GenerateError::for_object(
        GenerateErrorType::InvalidModel,
        format!("{context} requires {name} to reference platform.\"user\" (id) ON DELETE RESTRICT"),
        format!("{}.{}.{name}", table.schema(), table.name()),
    ))
}

fn validate_query<'a>(
    model: &ModelDeclaration,
    model_name: &wamn_package::manifest::source_name::SourceName,
    table: &Table,
    operation: &'a OperationDeclaration,
) -> Result<&'a PaginationDeclaration, GenerateError> {
    let context = format!("{model_name}.query");
    validate_filters(model, model_name, table, operation, &context)?;
    validate_search(model_name, table, operation, &context)?;
    validate_paging(model, model_name, table, operation, &context)
}

fn validate_filters(
    model: &ModelDeclaration,
    model_name: &SourceName,
    table: &Table,
    operation: &OperationDeclaration,
    context: &str,
) -> Result<(), GenerateError> {
    let mut filter_fields = BTreeSet::new();
    for filter in &operation.filters {
        let column = validate_field(table, model_name, &filter.field)?;
        // A value domain is matched whole, and only text holds a part. A range
        // orders numbers and times, and only a nullable column is ever empty.
        let takes = match filter.match_mode {
            FilterMatch::Exact => None,
            FilterMatch::Contains | FilterMatch::Prefix => Some((
                column.column_type() == SqlValueType::Text
                    && !model.enum_fields.contains_key(&filter.field),
                "only a text field with no declared values takes",
            )),
            FilterMatch::Range => Some((
                matches!(
                    column.column_type(),
                    SqlValueType::Int32
                        | SqlValueType::Float64
                        | SqlValueType::Numeric
                        | SqlValueType::Timestamptz
                ),
                "only an int32, float64, numeric or timestamptz field takes",
            )),
            FilterMatch::IsNull => Some((column.nullable(), "only a nullable field takes")),
        };
        // A band is a required range over time, and only a band has a default.
        if (filter.required
            && (filter.match_mode != FilterMatch::Range
                || column.column_type() != SqlValueType::Timestamptz))
            || (filter.default.is_some() && !filter.required)
            || filter.default.is_some_and(|default| default.last_days == 0)
        {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!(
                    "{context} filter {} is required or has a default, which only a range on a timestamptz field that is required takes, with a default of at least one day",
                    filter.field
                ),
            ));
        }
        if let Some((false, which)) = takes {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!(
                    "{context} filter {} matches by {}, which {which} it",
                    filter.field,
                    filter.match_mode.as_str()
                ),
            ));
        }
        if !filter_fields.insert(filter.field.as_str()) {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} repeats filter field {}", filter.field),
            ));
        }
    }
    Ok(())
}

fn validate_search(
    model_name: &SourceName,
    table: &Table,
    operation: &OperationDeclaration,
    context: &str,
) -> Result<(), GenerateError> {
    if let Some(search) = &operation.search {
        let mut fields = BTreeSet::new();
        if search.fields.is_empty() {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} search names no field"),
            ));
        }
        for field in &search.fields {
            validate_field(table, model_name, field)?;
            // The search matches a part of the text, as a contains filter does.
            let text = table
                .columns()
                .iter()
                .any(|column| column.name() == field && column.column_type() == SqlValueType::Text);
            if !text || !fields.insert(field.as_str()) {
                return Err(GenerateError::new(
                    GenerateErrorType::InvalidOperation,
                    format!("{context} search field {field} must be a text field named once"),
                ));
            }
        }
    }
    Ok(())
}

fn validate_paging<'a>(
    model: &ModelDeclaration,
    model_name: &SourceName,
    table: &Table,
    operation: &'a OperationDeclaration,
    context: &str,
) -> Result<&'a PaginationDeclaration, GenerateError> {
    if let Some(sort) = &operation.sort {
        if sort.fields.is_empty()
            || sort.directions.is_empty()
            || sort.fields.iter().collect::<BTreeSet<_>>().len() != sort.fields.len()
            || sort.directions.iter().collect::<BTreeSet<_>>().len() != sort.directions.len()
        {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} sort must be a nonempty finite product"),
            ));
        }
        for field in &sort.fields {
            if *field != model.default_sort.field {
                validate_sort_field(table, model_name, context, field)?;
            }
        }
    }
    let limit = operation.limit.as_ref().ok_or_else(|| {
        GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!("{context} requires an explicit limit contract"),
        )
    })?;
    if *limit != PAGE_LIMIT {
        return Err(GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!(
                "{context} limit must default to {} and accept exactly {}..={}",
                PAGE_LIMIT.default, PAGE_LIMIT.minimum, PAGE_LIMIT.maximum
            ),
        ));
    }
    let pagination = operation.pagination.as_ref().ok_or_else(|| {
        GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!("{context} requires keyset pagination"),
        )
    })?;
    let default_sort = &model.default_sort;
    if let Some(sort) = &operation.sort
        && (!sort.fields.contains(&default_sort.field)
            || !sort.directions.contains(&default_sort.direction))
    {
        return Err(GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!("{context} default sort must be one of its declared sorts"),
        ));
    }
    if pagination.tie_breaker.field != "id" {
        return Err(GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!("{context} requires id as the tie-breaker"),
        ));
    }
    if let Some(authored) = &operation.authored_sql {
        let sort = operation.sort.as_ref().ok_or_else(|| {
            GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} authored variants require an explicit sort declaration"),
            )
        })?;
        validate_authored_variants(context, sort, default_sort, authored)?;
    }
    Ok(pagination)
}

fn validate_custom_operation_sql(
    catalog: &CatalogIr,
    manifest: &PackageManifest,
    operation: &wamn_package::local_operation::LocalOperation,
    declaration: &CustomOperationDeclaration,
) -> Result<(), GenerateError> {
    for relation in &declaration.relations {
        let table = catalog.table(relation.schema.as_str(), relation.table.as_str());
        let view = catalog.view(relation.schema.as_str(), relation.table.as_str());
        // A history table has the fixed columns and no constraint that an operation maps.
        let (columns, constraints) = match (table, view) {
            (Some(table), _) => (
                table.columns().iter().map(Column::name).collect(),
                table.constraints().iter().map(Constraint::name).collect(),
            ),
            (None, Some(view)) => (
                view.columns().iter().map(ViewColumn::name).collect(),
                BTreeSet::new(),
            ),
            (None, None)
                if logged_history_tables(manifest).any(|(schema, history)| {
                    schema == relation.schema && history == relation.table
                }) =>
            {
                (
                    HISTORY_COLUMNS.iter().map(|(name, _)| *name).collect(),
                    BTreeSet::new(),
                )
            }
            (None, None) => {
                return Err(GenerateError::for_object(
                    GenerateErrorType::UnknownRelation,
                    format!("{operation} references an unknown relation"),
                    format!("{}.{}", relation.schema, relation.table),
                ));
            }
        };
        for fields in [
            &relation.select_fields,
            &relation.insert_fields,
            &relation.update_fields,
        ] {
            validate_static_sql_relation_fields(operation, relation, &columns, fields)?;
        }
        for name in &relation.constraints {
            if !constraints.contains(name.as_str()) {
                return Err(GenerateError::for_object(
                    GenerateErrorType::InvalidOperation,
                    format!("{operation} requires named constraint {name}"),
                    format!("{}.{}", relation.schema, relation.table),
                ));
            }
        }
    }
    validate_constraint_error_mappings(catalog, operation, declaration)?;
    Ok(())
}

fn validate_static_sql_relation_fields(
    operation: &wamn_package::local_operation::LocalOperation,
    relation: &wamn_package::manifest::StaticSqlRelationDeclaration,
    columns: &BTreeSet<&str>,
    fields: &[wamn_package::manifest::source_name::SourceName],
) -> Result<(), GenerateError> {
    if let Some(field) = fields
        .iter()
        .find(|field| !columns.contains(field.as_str()))
    {
        return Err(GenerateError::for_object(
            GenerateErrorType::UnknownColumn,
            format!("{operation} privilege declaration names an unknown column"),
            format!("{}.{}.{}", relation.schema, relation.table, field),
        ));
    }
    Ok(())
}

fn validate_constraint_error_mappings(
    catalog: &CatalogIr,
    operation: &wamn_package::local_operation::LocalOperation,
    declaration: &CustomOperationDeclaration,
) -> Result<(), GenerateError> {
    for name in declaration.constraint_errors.keys() {
        custom_operation_constraint_origin(catalog, declaration, name.as_str()).ok_or_else(
            || {
                GenerateError::for_object(
                    GenerateErrorType::InvalidOperation,
                    format!("{operation} maps undeclared constraint {name}"),
                    name.to_string(),
                )
            },
        )?;
    }
    Ok(())
}

/// Admit one reported DELETE target, or refuse it with the reason.
///
/// A DELETE FROM removes the row, so only a model that declares
/// `delete_mode: hard` admits one. A tombstone delete is an UPDATE and removes
/// no row, and a relation that no model declares carries no delete authority at
/// all. The lexer reports the target; this decides it against the manifest.
fn validate_delete_target(
    manifest: &PackageManifest,
    schemas: &BTreeSet<&str>,
    operation: &wamn_package::local_operation::LocalOperation,
    path: &str,
    target: &str,
) -> Result<(), GenerateError> {
    let model = manifest
        .models
        .values()
        .find(|model| model.table == target && schemas.contains(model.schema.as_str()));
    let refusal = match model.map(|model| model.delete_mode) {
        Some(Some(DeleteMode::Hard)) => return Ok(()),
        Some(Some(DeleteMode::Tombstone)) => {
            "declares delete_mode: tombstone, and a tombstone delete is an UPDATE that removes no row"
        }
        Some(None) => "declares no delete_mode",
        None => "is not a declared model",
    };
    Err(GenerateError::for_path(
        GenerateErrorType::InvalidOperation,
        format!("{operation} SQL deletes from {target}, which {refusal}"),
        path,
    ))
}

/// What one custom operation's statements do to each relation they reach,
/// keyed by table: its schema, the access SQL analysis derives, and the
/// constraints the statements name as conflict targets.
///
/// SQL analysis resolves a table by its name over the relations of the package's
/// own schemas, so a table name that two of them share refuses.
pub(super) fn derive_relation_access(
    catalog: &CatalogIr,
    manifest: &PackageManifest,
    authored_sql: &[AuthoredSql<'_>],
    operation: &wamn_package::local_operation::LocalOperation,
    declaration: &CustomOperationDeclaration,
) -> Result<BTreeMap<String, DerivedRelation>, GenerateError> {
    let relations = package_relations(catalog, manifest, operation.as_str())?;
    let schemas = relations
        .schemas
        .iter()
        .map(wamn_package::canonical_name::CanonicalName::as_str)
        .collect::<BTreeSet<_>>();
    let (owners, relation_fields) = (&relations.owners, &relations.fields);
    let mut derived = BTreeMap::<String, DerivedRelation>::new();
    for statement in declaration.statements.values() {
        let source = authored_sql
            .iter()
            .find(|source| source.path == statement.path)
            .expect("authored-source validation supplied every custom-operation statement");
        let analysis =
            crate::sql_analysis::analyze(source.bytes, relation_fields).map_err(|detail| {
                GenerateError::for_path(
                    detail.error_type(),
                    format!(
                        "{} cannot derive exact relation access: {detail}",
                        statement.path
                    ),
                    statement.path.as_str(),
                )
            })?;
        let statement_access = analysis.access;
        for (table, access) in &statement_access {
            if (!access.insert_fields.is_empty()
                || !access.update_fields.is_empty()
                || access.delete
                || access.lock)
                && catalog.view(&owners[table], table).is_some()
            {
                return Err(GenerateError::for_path(
                    GenerateErrorType::InvalidOperation,
                    format!(
                        "{} writes or locks a read-only view {}.{table}",
                        statement.path, owners[table]
                    ),
                    statement.path.as_str(),
                ));
            }
        }
        let deleted = analysis.deletes;
        for target in &deleted {
            validate_delete_target(manifest, &schemas, operation, &statement.path, target)?;
        }
        for (table, observed) in statement_access {
            let schema = owners[&table].clone();
            let aggregate = &mut derived
                .entry(table)
                .or_insert_with(|| DerivedRelation {
                    schema,
                    access: crate::sql_analysis::RelationAccess::default(),
                    constraints: BTreeSet::new(),
                })
                .access;
            aggregate.select_fields.extend(observed.select_fields);
            aggregate.insert_fields.extend(observed.insert_fields);
            aggregate.update_fields.extend(observed.update_fields);
            aggregate.lock |= observed.lock;
            aggregate.delete |= observed.delete;
        }
        for name in analysis.constraints {
            let relation = defining_relation(catalog, &mut derived, &name).ok_or_else(|| {
                GenerateError::for_path(
                    GenerateErrorType::InvalidOperation,
                    format!(
                        "{} names conflict target {name}, which no relation it reaches defines",
                        statement.path
                    ),
                    statement.path.as_str(),
                )
            })?;
            relation.constraints.insert(name);
        }
    }
    Ok(derived)
}

/// The relations of the package's own schemas that its SQL can name: each
/// relation's schema and columns, keyed by name, as SQL analysis reads them.
struct PackageRelations {
    schemas: Vec<wamn_package::canonical_name::CanonicalName>,
    owners: BTreeMap<String, String>,
    fields: BTreeMap<String, BTreeSet<String>>,
}

/// Read tables, views, and logged history tables from the package catalog.
/// A relation name that two package schemas share refuses.
fn package_relations(
    catalog: &CatalogIr,
    manifest: &PackageManifest,
    subject: &str,
) -> Result<PackageRelations, GenerateError> {
    let schemas = crate::materialize::app_schemas(manifest)?;
    let mut owners = BTreeMap::<String, String>::new();
    let mut relation_fields = BTreeMap::<String, BTreeSet<String>>::new();
    let schema_set = schemas
        .iter()
        .map(wamn_package::canonical_name::CanonicalName::as_str)
        .collect::<BTreeSet<_>>();
    let tables = catalog
        .tables()
        .iter()
        .filter(|table| schema_set.contains(table.schema()))
        .map(|table| {
            (
                table.schema(),
                table.name().to_owned(),
                table
                    .columns()
                    .iter()
                    .map(|column| column.name().to_owned())
                    .collect::<BTreeSet<_>>(),
            )
        })
        .chain(
            catalog
                .views()
                .iter()
                .filter(|view| schema_set.contains(view.schema()))
                .map(|view| {
                    (
                        view.schema(),
                        view.name().to_owned(),
                        view.columns()
                            .iter()
                            .map(|column| column.name().to_owned())
                            .collect::<BTreeSet<_>>(),
                    )
                }),
        )
        .chain(
            logged_history_tables(manifest)
                .filter(|(schema, _)| schema_set.contains(schema))
                .map(|(schema, history)| {
                    (
                        schema,
                        history,
                        HISTORY_COLUMNS
                            .iter()
                            .map(|(name, _)| (*name).to_owned())
                            .collect(),
                    )
                }),
        );
    for (schema, table, columns) in tables {
        if let Some(other) = owners.insert(table.clone(), schema.to_owned()) {
            return Err(GenerateError::for_object(
                GenerateErrorType::InvalidOperation,
                format!(
                    "{subject} cannot derive its relations: schemas {other} and {schema} both define {table}"
                ),
                table,
            ));
        }
        relation_fields.insert(table, columns);
    }
    Ok(PackageRelations {
        schemas,
        owners,
        fields: relation_fields,
    })
}

/// One relation that a custom operation's statements reach.
#[derive(Debug)]
pub(super) struct DerivedRelation {
    schema: String,
    access: crate::sql_analysis::RelationAccess,
    /// The constraints the operation relies on that this relation defines.
    constraints: BTreeSet<String>,
}

/// The reached relation that defines a constraint or an exclusion of this name.
fn defining_relation<'a>(
    catalog: &CatalogIr,
    derived: &'a mut BTreeMap<String, DerivedRelation>,
    name: &str,
) -> Option<&'a mut DerivedRelation> {
    derived
        .iter_mut()
        .find(|(table, relation)| {
            catalog.table(&relation.schema, table).is_some_and(|table| {
                table
                    .constraints()
                    .iter()
                    .any(|constraint| constraint.name() == name)
                    || table
                        .exclusions()
                        .iter()
                        .any(|exclusion| exclusion.name() == name)
            })
        })
        .map(|(_, relation)| relation)
}

/// The relations of one custom operation, derived from its statements.
///
/// A relation requires each constraint that the statements name as a conflict
/// target, and each constraint that the operation maps to an error. A mapped
/// constraint belongs to the reached relation that defines it.
pub(super) fn derive_relations(
    catalog: &CatalogIr,
    manifest: &PackageManifest,
    authored_sql: &[AuthoredSql<'_>],
    operation: &wamn_package::local_operation::LocalOperation,
    declaration: &CustomOperationDeclaration,
) -> Result<Vec<StaticSqlRelationDeclaration>, GenerateError> {
    let mut derived =
        derive_relation_access(catalog, manifest, authored_sql, operation, declaration)?;
    if derived.is_empty() && !declaration.statements.is_empty() {
        return Err(GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!("{operation} SQL reaches no relation of the package"),
        ));
    }
    for name in declaration.constraint_errors.keys() {
        defining_relation(catalog, &mut derived, name.as_str())
            .ok_or_else(|| {
                GenerateError::for_object(
                    GenerateErrorType::InvalidOperation,
                    format!(
                        "{operation} maps constraint {name}, which no relation its SQL reaches defines"
                    ),
                    name.to_string(),
                )
            })?
            .constraints
            .insert(name.to_string());
    }
    derived
        .into_iter()
        .map(|(table, relation)| {
            Ok(StaticSqlRelationDeclaration {
                schema: relation.schema.try_into()?,
                table: table.try_into()?,
                select_fields: relation
                    .access
                    .select_fields
                    .into_iter()
                    .map(wamn_package::manifest::source_name::SourceName::try_from)
                    .collect::<Result<_, _>>()?,
                insert_fields: relation
                    .access
                    .insert_fields
                    .into_iter()
                    .map(wamn_package::manifest::source_name::SourceName::try_from)
                    .collect::<Result<_, _>>()?,
                update_fields: relation
                    .access
                    .update_fields
                    .into_iter()
                    .map(wamn_package::manifest::source_name::SourceName::try_from)
                    .collect::<Result<_, _>>()?,
                delete: relation.access.delete,
                lock: relation.access.lock,
                constraints: relation
                    .constraints
                    .into_iter()
                    .map(wamn_package::manifest::source_name::SourceName::try_from)
                    .collect::<Result<_, _>>()?,
            })
        })
        .collect::<Result<_, GenerateError>>()
}

fn validate_sort_field(
    table: &Table,
    model_name: &wamn_package::manifest::source_name::SourceName,
    context: &str,
    field: &str,
) -> Result<(), GenerateError> {
    let column = validate_field(table, model_name, field)?;
    if column.nullable()
        || matches!(
            column.column_type(),
            SqlValueType::Float64 | SqlValueType::Bytes | SqlValueType::Json
        )
    {
        Err(GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!("{context} cannot keyset-sort nullable or unsupported field {field}"),
        ))
    } else {
        Ok(())
    }
}

fn validate_authored_variants(
    context: &str,
    sort: &SortDeclaration,
    default_sort: &SortKey,
    authored: &AuthoredSqlDeclaration,
) -> Result<(), GenerateError> {
    let variant_count = sort.fields.len() * sort.directions.len();
    if validate_authored_path(&authored.default).is_err()
        || authored.variants.len() != variant_count
    {
        return Err(GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!(
                "{context} authored SQL must provide {variant_count} safe package-relative variants"
            ),
        ));
    }
    let expected = sort.fields.iter().flat_map(|field| {
        sort.directions
            .iter()
            .map(move |direction| (field.as_str(), *direction))
    });
    let mut paths = BTreeSet::new();
    for ((expected_field, expected_direction), variant) in expected.zip(&authored.variants) {
        if variant.field != expected_field
            || variant.direction != expected_direction
            || validate_authored_path(&variant.path).is_err()
            || !paths.insert(variant.path.as_str())
        {
            return Err(GenerateError::new(
                GenerateErrorType::InvalidOperation,
                format!("{context} authored variants must follow declared field/direction order"),
            ));
        }
    }
    let default_variant = authored.variants.iter().find(|variant| {
        variant.field == default_sort.field && variant.direction == default_sort.direction
    });
    if default_variant.map(|variant| variant.path.as_str()) != Some(authored.default.as_str()) {
        return Err(GenerateError::new(
            GenerateErrorType::InvalidOperation,
            format!("{context} default SQL must be the variant for the default sort"),
        ));
    }
    Ok(())
}

pub(super) fn validate_authored_sources(
    manifest: &PackageManifest,
    authored_sql: &[AuthoredSql<'_>],
) -> Result<(), GenerateError> {
    let expected = authored_paths(
        &manifest.models,
        manifest
            .custom_operations
            .values()
            .flat_map(|operation| operation.statements.values())
            .map(|statement| statement.path.as_str()),
    );
    let mut supplied = BTreeSet::new();
    for source in authored_sql {
        if validate_authored_path(source.path).is_err() || !supplied.insert(source.path) {
            return Err(GenerateError::for_path(
                GenerateErrorType::DuplicatePath,
                "authored SQL path is unsafe or repeated",
                source.path,
            ));
        }
    }
    if let Some(path) = expected.difference(&supplied).next() {
        return Err(GenerateError::for_path(
            GenerateErrorType::MissingAuthoredSql,
            "manifest-authored SQL path was not supplied",
            *path,
        ));
    }
    if let Some(path) = supplied.difference(&expected).next() {
        return Err(GenerateError::for_path(
            GenerateErrorType::UnexpectedAuthoredSql,
            "supplied SQL path is not referenced by the manifest",
            *path,
        ));
    }
    let schemas = manifest
        .models
        .values()
        .map(|model| model.schema.as_str())
        .chain(manifest.custom_operations.values().flat_map(|operation| {
            operation
                .relations
                .iter()
                .map(|relation| relation.schema.as_str())
        }))
        .collect::<BTreeSet<_>>();
    for source in authored_sql {
        for schema in &schemas {
            if contains_schema_qualified_reference(source.bytes, schema) {
                return Err(GenerateError::for_path(
                    GenerateErrorType::SchemaQualifiedSql,
                    format!(
                        "{} selects schema `{schema}`; the corpus must inherit the host search path",
                        source.path
                    ),
                    source.path,
                ));
            }
        }
    }
    Ok(())
}

/// Each authored query file implements the match mode that each filter of its
/// operation declares (wamn-efxf). Filter `n` binds `$n`, as it does in a
/// generated query.
fn validate_authored_query_filters(
    manifest: &PackageManifest,
    authored_sql: &[AuthoredSql<'_>],
) -> Result<(), GenerateError> {
    for (model_name, model) in &manifest.models {
        for (operation_name, operation) in &model.operations {
            let Some(authored) = &operation.authored_sql else {
                continue;
            };
            let operation_name = operation_name.as_str();
            for variant in &authored.variants {
                let path = variant.path.as_str();
                let Some(source) = authored_sql.iter().find(|source| source.path == path) else {
                    continue;
                };
                for (index, filter) in operation.filters.iter().enumerate() {
                    let parameter = u32::try_from(index + 1).expect("a query has few filters");
                    let declared = filter.match_mode;
                    let refusal =
                        match crate::sql_analysis::filter_predicate(source.bytes, parameter) {
                            Some((Some(found), _)) if found == declared => continue,
                            Some((Some(found), line)) => format!(
                                "{path}:{line}: {model_name}.{operation_name} filter `{}` declares \
                             match {}, but its predicate on ${parameter} matches {}",
                                filter.field,
                                declared.as_str(),
                                found.as_str()
                            ),
                            Some((None, line)) => format!(
                                "{path}:{line}: {model_name}.{operation_name} filter `{}` declares \
                             match {}, but its predicate on ${parameter} matches no filter mode",
                                filter.field,
                                declared.as_str()
                            ),
                            None => format!(
                                "{path}: {model_name}.{operation_name} filter `{}` declares match \
                             {}, but the file never reads ${parameter}",
                                filter.field,
                                declared.as_str()
                            ),
                        };
                    return Err(GenerateError::for_path(
                        GenerateErrorType::InvalidOperation,
                        refusal,
                        path,
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Refuse authored SQL for a model query that generation writes itself.
///
/// Generation writes a model query from its filters, search and sort: one
/// table, no aggregate and no window. Authored SQL whose every variant reads
/// the model's table and no other, with no `GROUP BY` and no `OVER (`, is such a query,
/// so the author states its sort and filters and no SQL. Authored SQL stays for
/// a query that joins, aggregates or windows. A variant SQL analysis cannot read
/// stays authored, because generation never rewrites SQL it did not write.
fn refuse_generator_owned_queries(
    catalog: &CatalogIr,
    manifest: &PackageManifest,
    authored_sql: &[AuthoredSql<'_>],
) -> Result<(), GenerateError> {
    for (model_name, model) in &manifest.models {
        for (action, operation) in &model.operations {
            let Some(authored) = &operation.authored_sql else {
                continue;
            };
            let context = format!("{model_name}.{}", action.as_str());
            let relations = package_relations(catalog, manifest, &context)?;
            let generator_owned = authored.variants.iter().all(|variant| {
                authored_sql
                    .iter()
                    .find(|source| source.path == variant.path)
                    .is_some_and(|source| {
                        !crate::sql_analysis::groups_or_windows(source.bytes)
                            && crate::sql_analysis::relation_access(source.bytes, &relations.fields)
                                .is_ok_and(|access| {
                                    access.len() == 1 && access.contains_key(model.table.as_str())
                                })
                    })
            });
            if generator_owned {
                return Err(GenerateError::for_path(
                    GenerateErrorType::InvalidOperation,
                    format!(
                        "{context} authored_sql reads only {} with no GROUP BY and no window, so generation writes it from its sort and filters; remove authored_sql and its files",
                        model.table
                    ),
                    authored.default.as_str(),
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn authored_paths<'a>(
    models: &'a BTreeMap<SourceName, ModelDeclaration>,
    statements: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<&'a str> {
    models
        .values()
        .flat_map(|model| model.operations.values())
        .filter_map(|operation| operation.authored_sql.as_ref())
        .flat_map(|authored| {
            std::iter::once(authored.default.as_str()).chain(
                authored
                    .variants
                    .iter()
                    .map(|variant| variant.path.as_str()),
            )
        })
        .chain(statements)
        .collect()
}

pub(super) fn authored_sql_map(
    sources: &[AuthoredSql<'_>],
) -> Result<BTreeMap<String, Vec<u8>>, GenerateError> {
    let mut map = BTreeMap::new();
    for source in sources {
        if map
            .insert(source.path.to_owned(), source.bytes.to_vec())
            .is_some()
        {
            return Err(GenerateError::for_path(
                GenerateErrorType::DuplicatePath,
                "authored SQL path is repeated",
                source.path,
            ));
        }
    }
    Ok(map)
}

fn validate_field<'a>(
    table: &'a Table,
    model_name: &wamn_package::manifest::source_name::SourceName,
    field: &str,
) -> Result<&'a Column, GenerateError> {
    column(table, field).ok_or_else(|| {
        GenerateError::for_object(
            GenerateErrorType::UnknownColumn,
            format!("{model_name} references unknown field {field}"),
            field,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{derive_relations, validate_custom_operation_sql};
    use crate::generate::AuthoredSql;
    use serde_json::json;
    use wamn_component_policy::PackageManifest;
    use wamn_scalar::SqlValueType;
    use wamn_schema::ir::{CatalogIr, Column, Table, View, ViewBaseTable, ViewColumn};

    #[test]
    fn authored_view_access_uses_only_selected_columns() {
        let catalog = CatalogIr::new(vec![Table::new(
            "inventory",
            "private_item",
            vec![Column::new("id", SqlValueType::Uuid, false, None, None)],
            vec![],
            vec![],
        )])
        .with_views(vec![View::new(
            "inventory",
            "item_report",
            vec![
                ViewColumn::new("id", SqlValueType::Uuid),
                ViewColumn::new("label", SqlValueType::Text),
                ViewColumn::new("private_note", SqlValueType::Text),
            ],
            vec![ViewBaseTable::new("inventory", "private_item")],
        )]);
        let mut manifest = PackageManifest::from_slice(
            &serde_json::to_vec(&json!({
                "package": {"id": "view_fixture", "version": "1.0.0"},
                "models": {"private_item": {
                    "schema": "inventory", "table": "private_item", "owner": "view_fixture",
                    "default_sort": {"field": "id", "direction": "ascending"},
                    "operations": {}, "audit_log": {"columns": [], "retention": "none"}
                }},
                "components": {"inventory": {}},
                "connections": {},
                "custom_operations": {"inventory.report": {
                    "type": "projection", "visibility": "public", "permission": "inventory.report",
                    "connection": "postgres", "input": {"fields": []},
                    "result": {"class": "one", "fields": [{"path": "id", "type": "uuid", "nullable": false}]},
                    "errors": ["invalid_input", "not_found", "retry", "timeout", "permission_denied", "internal_error"],
                    "statements": {"report": {"path": "query/report.sql", "fetch": "optional_one",
                        "parameters": [], "row": [{"name": "id", "type": "uuid", "nullable": false}]}}
                }}
            }))
            .unwrap(),
        )
        .unwrap();
        let sources = [AuthoredSql::new(
            "query/report.sql",
            b"SELECT id FROM item_report WHERE label = 'visible'",
        )];
        let declaration = &manifest.custom_operations["inventory.report"];
        let relations = derive_relations(
            &catalog,
            &manifest,
            &sources,
            &"inventory.report".parse().unwrap(),
            declaration,
        )
        .expect("derive the view access from its statement");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].table, "item_report");
        assert_eq!(relations[0].select_fields, ["id", "label"]);
        manifest
            .custom_operations
            .get_mut("inventory.report")
            .unwrap()
            .relations = relations;
        validate_custom_operation_sql(
            &catalog,
            &manifest,
            &"inventory.report".parse().unwrap(),
            &manifest.custom_operations["inventory.report"],
        )
        .expect("accept the derived view relation");
        for sql in [
            "INSERT INTO item_report (id) VALUES ($1)",
            "UPDATE item_report SET label = $1",
            "DELETE FROM item_report",
            "SELECT id FROM item_report FOR UPDATE",
        ] {
            let sources = [AuthoredSql::new("query/report.sql", sql.as_bytes())];
            let _error = derive_relations(
                &catalog,
                &manifest,
                &sources,
                &"inventory.report".parse().unwrap(),
                &manifest.custom_operations["inventory.report"],
            )
            .expect_err("a view cannot derive write grants");
        }
    }
}
