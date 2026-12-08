//! Build refusals of the package's numbering and caller-filled columns
//! (docs/architecture/data-access.md#declaration).
//!
//! A sequence's pattern parses with the one parser, [`wamn_number_pattern`].
//! A `number` field and an `actor` field are filled by generated SQL, so no
//! write may supply either. A sequence is independent of the records: any
//! command can call it through the generated `sequences::<name>::next`, and a
//! numbered field is one caller, whose model must have a field for each key
//! the pattern names. A package with models runs on `cloud` only. An
//! overlay numbers, stamps and keys only the relation owner's fields.

use wamn_number_pattern::{Key, Pattern, Policy};
use wamn_scalar::SqlValueType;

use super::BTreeMap;
use super::validation::ValidatedModel;
use crate::key::primary_key;
use wamn_component_policy::PackageManifest;
use wamn_package::manifest::source_name::SourceName;
use wamn_package::manifest::{CrudAction, ModelDeclaration};
use wamn_package::manifest::{FieldRole, Target};
use wamn_package::manifest::{
    ManifestError as GenerateError, ManifestErrorType as GenerateErrorType,
};

/// Refuse what the package's numbering declarations cannot mean.
///
/// Validation of every model ran first, so each model resolves its relation.
pub(super) fn validate_numbering<'a>(
    models: &BTreeMap<SourceName, ValidatedModel<'_>>,
    manifest: &'a PackageManifest,
) -> Result<BTreeMap<&'a SourceName, Pattern>, GenerateError> {
    if !manifest.models.is_empty()
        && manifest
            .targets
            .iter()
            .any(|target| *target != Target::Cloud)
    {
        return Err(GenerateError::new(
            GenerateErrorType::InvalidManifest,
            "a package with models runs on cloud only: set targets = [\"cloud\"] or move the models to a cloud package",
        ));
    }
    let patterns = sequence_patterns(manifest)?;
    for (model_name, model) in &manifest.models {
        let table = &models[model_name];
        validate_model_fields(manifest, model_name, model, table)?;
        if let Some((field, sequence)) = model.number_field() {
            validate_numbered_field(
                model_name,
                model,
                table,
                field,
                sequence.as_str(),
                &patterns[sequence],
            )?;
        }
    }
    refuse_supplied_fields(manifest)?;
    Ok(patterns)
}

/// Each sequence's parsed pattern, by name.
fn sequence_patterns(
    manifest: &PackageManifest,
) -> Result<BTreeMap<&wamn_package::manifest::source_name::SourceName, Pattern>, GenerateError> {
    manifest
        .sequences
        .iter()
        .map(|(name, declaration)| {
            let pattern = wamn_number_pattern::parse(&declaration.pattern).map_err(|source| {
                GenerateError::new(
                    GenerateErrorType::InvalidManifest,
                    format!("sequence {name} has an invalid pattern: {source}"),
                )
            })?;
            Ok((name, pattern))
        })
        .collect()
}

fn validate_model_fields(
    manifest: &PackageManifest,
    model_name: &wamn_package::manifest::source_name::SourceName,
    model: &ModelDeclaration,
    table: &ValidatedModel<'_>,
) -> Result<(), GenerateError> {
    let invalid = |detail: String| GenerateError::new(GenerateErrorType::InvalidModel, detail);
    let mut numbered = None;
    for (field, declaration) in &model.fields {
        if field == "id" && declaration.role.is_some() {
            return Err(invalid(format!(
                "{model_name}.id is the key and cannot have a server-assigned role"
            )));
        }
        let column = table.column(field)?;
        if declaration.number.is_none() && declaration.role.is_none() {
            continue;
        }
        // The relation owner's inserts and updates fill the column too, so a
        // column it does not have is never numbered or stamped.
        if model.field_owner(field) != &model.owner {
            return Err(invalid(format!(
                "{model_name}.{field} belongs to {}, not to the relation owner {}; only the relation owner's fields are numbered or stamped",
                model.field_owner(field),
                model.owner
            )));
        }
        if declaration.role == Some(FieldRole::Actor) {
            let ty = column.column_type();
            if !matches!(field.as_str(), "created_by" | "updated_by") || ty != SqlValueType::Uuid {
                return Err(invalid(format!(
                    "{model_name}.{field} is an actor field, which must be a uuid field named created_by or updated_by"
                )));
            }
        }
        let Some(sequence) = &declaration.number else {
            continue;
        };
        if declaration.role.is_some() {
            return Err(invalid(format!(
                "{model_name}.{field} is numbered and has a role; a field is filled one way"
            )));
        }
        if !manifest.sequences.contains_key(sequence) {
            return Err(invalid(format!(
                "{model_name}.{field} numbers from undeclared sequence {sequence}"
            )));
        }
        if let Some(other) = numbered.replace(field) {
            return Err(invalid(format!(
                "{model_name} numbers two fields, {other} and {field}; number one"
            )));
        }
    }
    Ok(())
}

/// A numbered field is separate from the row id.
fn validate_numbered_field(
    model_name: &wamn_package::manifest::source_name::SourceName,
    model: &ModelDeclaration,
    table: &ValidatedModel<'_>,
    field: &str,
    sequence: &str,
    pattern: &Pattern,
) -> Result<(), GenerateError> {
    let invalid = |detail: String| GenerateError::new(GenerateErrorType::InvalidModel, detail);
    let key = primary_key(table.table);
    if key == Some(field) {
        return Err(invalid(format!(
            "{model_name}.{field} is the key and cannot be numbered"
        )));
    }
    let ty = table.column(field)?.column_type();
    if !matches!(
        ty,
        SqlValueType::Text | SqlValueType::Int32 | SqlValueType::Int64
    ) {
        return Err(invalid(format!(
            "{model_name}.{field} is {}; a numbered field must be text, int32 or int64",
            ty.as_str()
        )));
    }
    if ty != SqlValueType::Text && !pattern.is_bare_counter() {
        return Err(invalid(format!(
            "{model_name}.{field} is {}, so sequence {sequence} requires a single unkeyed decimal counter without padding",
            ty.as_str()
        )));
    }
    for counter in pattern.counters() {
        if let Policy::Per(Key::Field(name)) = counter.policy()
            && key == Some(&**name)
        {
            return Err(invalid(format!(
                "sequence {sequence} counter {} is per= the key field {model_name}.{name}; the same key would mean the same number",
                counter.name()
            )));
        }
    }
    let writable = model
        .operations
        .get(&CrudAction::Create)
        .map(|create| create.writable_fields.as_slice());
    // The generated insert passes the model's fields as the keys, so the
    // model needs a field for each key the pattern names.
    for name in pattern.fields() {
        let Ok(named) = table.column(name) else {
            return Err(invalid(format!(
                "{model_name}.{field} numbers from sequence {sequence}, whose pattern names key {name}, but {model_name} has no field {name}: the generated insert passes the model's fields as the keys"
            )));
        };
        if model.field_owner(name) != &model.owner {
            return Err(invalid(format!(
                "{model_name}.{field} numbers from sequence {sequence}, whose pattern names key {name}, but {model_name}.{name} belongs to {}, not to the relation owner {}",
                model.field_owner(name),
                model.owner
            )));
        }
        if matches!(
            named.column_type(),
            SqlValueType::Bytes | SqlValueType::Json
        ) {
            return Err(invalid(format!(
                "sequence {sequence} names {model_name}.{name}, a {} field, which has no text to render or key by",
                named.column_type().as_str()
            )));
        }
        if writable.is_some_and(|fields| !fields.iter().any(|candidate| candidate == name)) {
            return Err(invalid(format!(
                "{model_name}.create does not write {name}, which sequence {sequence} names; the generated insert passes it to number SQL, so make it writable"
            )));
        }
    }
    Ok(())
}

/// Refuse a write that supplies a `number` or an `actor` field: generated SQL
/// fills both, so the caller never does.
fn refuse_supplied_fields(manifest: &PackageManifest) -> Result<(), GenerateError> {
    for (model_name, model) in &manifest.models {
        let filled = model
            .number_field()
            .map(|(field, _)| field)
            .into_iter()
            .chain(model.actor_fields())
            .collect::<Vec<_>>();
        if filled.is_empty() {
            continue;
        }
        for (action, operation) in &model.operations {
            if let Some(field) = operation
                .writable_fields
                .iter()
                .find(|field| filled.contains(&field.as_str()))
            {
                return Err(supplied(
                    &wamn_package::local_operation::LocalOperation::try_from(format!(
                        "{model_name}.{}",
                        action.as_str()
                    ))?,
                    model_name,
                    field,
                ));
            }
        }
        for (operation_name, operation) in &manifest.custom_operations {
            for written in operation.relations.iter().filter(|written| {
                written.schema.as_str() == model.schema.as_str()
                    && written.table.as_str() == model.table.as_str()
            }) {
                if let Some(field) = written
                    .insert_fields
                    .iter()
                    .chain(&written.update_fields)
                    .find(|field| filled.contains(&field.as_str()))
                {
                    return Err(supplied(operation_name, model_name, field.as_str()));
                }
            }
        }
    }
    Ok(())
}

fn supplied(
    operation: &wamn_package::local_operation::LocalOperation,
    model_name: &wamn_package::manifest::source_name::SourceName,
    field: &str,
) -> GenerateError {
    GenerateError::new(
        GenerateErrorType::InvalidOperation,
        format!(
            "{operation} writes {model_name}.{field}, which generated SQL fills; remove it from the write"
        ),
    )
}
