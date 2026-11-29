//! Operation contracts, schema contracts, and their SQL output.

use super::adapter::{emit_custom_adapter, emit_model_adapters};
use super::rust::{emit_projection, emit_static_sql_projection, static_sql_rows, wamn_api};
use super::validation::{ValidatedAction, ValidatedModel};
use super::wit::access_error_literal;
use super::wit::emit_model_wit;
use super::{
    BTreeMap, CHANGES_STATEMENT, CREATE_KEY_FIELD, CREATE_STATEMENT, CURSOR_VERSION, CatalogIr,
    ConstraintType, StatementContract, StatementTransactionality, StatementValueContract, Table,
    Value, WamnApi, constraint_error_code, constraint_field, custom_operation_constraint_origin,
    json, operation_constraints, operation_exclusions, query_variants, server_owned_fields, sql,
    writable_path,
};
use wamn_component_policy::PackageManifest;
use wamn_package::manifest::{
    ContractFieldDeclaration, CrudAction, CustomOperationDeclaration,
    CustomOperationResultDeclaration, DeleteMode, FieldText, ModelDeclaration,
    OperationErrorDetailDeclaration, PAGE_LIMIT, ResultClass, canonical_operation_identity,
    custom_artifact_stem, rust_type_identifier,
};
use wamn_package::manifest::{
    FieldReference, OperationErrorDetailKey, StaticSqlRelationDeclaration, TombstoneColumn,
    authored_name,
};
use wamn_package::manifest::{
    ManifestError as GenerateError, ManifestErrorType as GenerateErrorType,
};
use wamn_package::operation_contract::{
    CountInput, ErrorCase, ErrorContract, ErrorDetail, ErrorOrigin, ExplicitNull, FeedCursorInput,
    FeedInput, FilterInput, IdempotencyInput, InputDeclaration, Omitted, PageCursorInput,
    PageLimitInput, PaginationInput, QuerySort, RawBodyInput, ScalarInput, SearchInput,
    ServerOwnedInput, SortInput, WritableInput,
};
use wamn_scalar::SqlValueType;

/// Request, result and refusal facts compiled once for a model action.
#[derive(Debug)]
pub(super) struct ModelOperation<'a> {
    pub result: CustomOperationResultDeclaration,
    pub refusals: BTreeMap<
        wamn_package::manifest::AccessOperationErrorLiteral,
        OperationErrorDetailDeclaration,
    >,
    pub validated: &'a ValidatedAction<'a>,
    pub guarded_fields: BTreeMap<String, String>,
}

/// Physical request field facts shared by the guest renderers.
#[derive(Debug)]
pub(super) struct ModelShape<'a> {
    pub model: &'a ValidatedModel<'a>,
    pub key: crate::key::KeyType,
    pub generated_id: bool,
}

impl<'a> ModelShape<'a> {
    pub fn column(&self, name: &str) -> Result<&'a super::Column, GenerateError> {
        self.model.column(name)
    }

    pub fn columns(&self) -> &'a [super::Column] {
        self.model.table.columns()
    }
}

/// The shared input of every model guest emitter.
#[derive(Debug)]
pub(super) struct ModelDescription<'a> {
    pub package: &'a wamn_package::manifest::PackageIdentity,
    pub name: &'a wamn_package::manifest::source_name::SourceName,
    pub min_lengths: &'a BTreeMap<String, u32>,
    pub shape: ModelShape<'a>,
    pub operations: BTreeMap<CrudAction, ModelOperation<'a>>,
    pub api: WamnApi,
    pub paths: &'a BTreeMap<String, Vec<String>>,
    pub feed: bool,
    pub number: Option<(
        &'a str,
        &'a wamn_package::manifest::source_name::SourceName,
        wamn_number_pattern::Pattern,
    )>,
}

/// The shared input of every authored-operation guest emitter.
#[derive(Debug)]
pub(super) struct CustomDescription<'a> {
    pub declaration: &'a CustomOperationDeclaration,
    pub statements: &'a BTreeMap<
        wamn_package::manifest::source_name::SourceName,
        wamn_package::manifest::StaticSqlStatementDeclaration,
    >,
    pub request: Vec<wamn_package::client_fields::FieldIr>,
    pub feed_key: Option<SqlValueType>,
    pub result: Option<std::borrow::Cow<'a, CustomOperationResultDeclaration>>,
    pub refusals:
        BTreeMap<wamn_package::manifest::source_name::SourceName, OperationErrorDetailDeclaration>,
    pub revision: Option<SqlValueType>,
    pub rows: Vec<super::RustRow>,
    pub accessors: Vec<super::StaticSqlAccessor>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "model emission owns the complete validated model and catalog context"
)]
pub(super) fn emit_model(
    files: &mut BTreeMap<String, Vec<u8>>,
    paths: super::OutputPaths<'_>,
    operations: &mut BTreeMap<
        wamn_package::local_operation::LocalOperation,
        super::OperationDescription,
    >,
    sql_corpus: &super::SqlCorpus<'_>,
    transactional: &StatementTransactionality,
    operation_sql: &BTreeMap<String, Vec<String>>,
    catalog: &CatalogIr,
    manifest: &PackageManifest,
    model_name: &wamn_package::manifest::source_name::SourceName,
    model: &ModelDeclaration,
    validated: &ValidatedModel<'_>,
) -> Result<(), GenerateError> {
    if validated.operations.is_empty() {
        return Ok(());
    }

    let key = validated.key()?;
    let api = wamn_api(catalog, model_name, model, validated, key, operation_sql)?;
    let mut compiled = BTreeMap::new();
    for (action, operation) in &validated.operations {
        let (description, facts) = describe_model_operation(
            catalog,
            sql_corpus,
            transactional,
            manifest,
            model_name,
            model,
            validated,
            key,
            *action,
            operation,
            &api,
        )?;
        operations.insert(
            wamn_package::local_operation::LocalOperation::try_from(format!(
                "{model_name}.{}",
                action.as_str()
            ))?,
            description,
        );
        compiled.insert(*action, facts);
    }
    let number = model.number_field().map(|(field, sequence)| {
        (
            field,
            sequence,
            wamn_number_pattern::parse(&manifest.sequences[sequence].pattern)
                .expect("validated number pattern"),
        )
    });
    let compiled = ModelDescription {
        package: &manifest.package,
        name: model_name,
        min_lengths: &model.min_lengths,
        shape: ModelShape {
            model: validated,
            key,
            generated_id: crate::key::database_generated(validated.table),
        },
        operations: compiled,
        api,
        paths: operation_sql,
        feed: model.feed_enabled(),
        number,
    };
    emit_model_wit(files, &compiled)?;
    emit_model_adapters(files, &compiled)?;
    super::data::emit_model_data(files, &compiled, &model.default_sort)?;
    super::component::emit_model_component(files, &compiled)?;
    emit_projection(files, paths, &compiled)
}

pub(super) fn compile_custom<'a>(
    operation: &'a CustomOperationDeclaration,
    sql: &'a CustomOperationDeclaration,
) -> CustomDescription<'a> {
    let mut result = operation.result.as_ref().map(std::borrow::Cow::Borrowed);
    let mut refusals: BTreeMap<_, _> = operation
        .errors
        .iter()
        .map(|literal| {
            (
                literal.clone(),
                wamn_package::manifest::custom_operation_error_detail(operation, literal.as_str()),
            )
        })
        .collect();
    let feed_key = if operation.feed == Some(true) {
        let result = result.as_mut().expect("validated feed result").to_mut();
        result.class = ResultClass::Page;
        if !result
            .fields
            .iter()
            .any(|field| field.path == "row_version")
        {
            result.fields.push(ContractFieldDeclaration {
                path: "row_version".to_owned(),
                ty: SqlValueType::Int64,
                nullable: false,
                revision: wamn_package::manifest::Revision::Flag(false),
                values: Vec::new(),
                label: None,
                description: None,
                references: None,
            });
        }
        refusals
            .entry("cursor_expired".parse().expect("fixed identifier"))
            .or_insert_with(|| {
                wamn_package::manifest::custom_operation_error_detail(operation, "cursor_expired")
            });
        let key = &operation
            .lists
            .as_ref()
            .expect("validated feed list")
            .key_field[0];
        Some(
            operation
                .statements
                .values()
                .next()
                .expect("validated statement")
                .row
                .iter()
                .find(|field| &field.name == key)
                .expect("validated key")
                .ty,
        )
    } else {
        None
    };
    let revision = result
        .as_ref()
        .and_then(|result| {
            result
                .fields
                .iter()
                .find(|field| field.revision.is_revision())
        })
        .map(|field| field.ty);
    let mut request = wamn_package::client_fields::authored_input_fields(&operation.input);
    request.retain(|field| field.path != "request_id");
    if crate::authored_wit::request_is_wrapped(operation.type_, operation.idempotent_by.as_ref())
        && let Some(value) = request.iter().position(|field| field.path == "value")
    {
        request = request.remove(value).children;
    }
    CustomDescription {
        declaration: operation,
        statements: &sql.statements,
        feed_key,
        request,
        result,
        revision,
        refusals,
        rows: static_sql_rows(sql),
        accessors: super::rust::static_sql_accessors(sql),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "emission shares the compiled SQL corpus and operation descriptions"
)]
pub(super) fn emit_custom_operation(
    files: &mut BTreeMap<String, Vec<u8>>,
    paths: super::OutputPaths<'_>,
    operations: &mut BTreeMap<
        wamn_package::local_operation::LocalOperation,
        super::OperationDescription,
    >,
    sql_corpus: &super::SqlCorpus<'_>,
    transactional: &StatementTransactionality,
    catalog: &CatalogIr,
    manifest: &PackageManifest,
    operation_name: &wamn_package::local_operation::LocalOperation,
    compiled: &BTreeMap<wamn_package::local_operation::LocalOperation, CustomDescription<'_>>,
) -> Result<(), GenerateError> {
    let operation = &compiled[operation_name];
    operations.insert(
        operation_name.to_owned(),
        describe_custom_operation(
            sql_corpus,
            transactional,
            catalog,
            manifest,
            operation_name,
            operation,
        )?,
    );
    let (group, local_name) = operation_name.as_str().split_once('.').ok_or_else(|| {
        GenerateError::new(
            GenerateErrorType::InvalidOperation,
            "custom operation needs a group and local name",
        )
    })?;
    emit_custom_adapter(files, group, local_name, operation)?;
    super::authored_feed::emit(files, manifest, operation_name, operation)?;
    if operation.statements.is_empty() {
        return Ok(());
    }
    emit_static_sql_projection(
        files,
        paths,
        &custom_artifact_stem(operation_name),
        operation,
    )
}

fn describe_custom_operation(
    sql_corpus: &super::SqlCorpus<'_>,
    transactional: &StatementTransactionality,
    catalog: &CatalogIr,
    manifest: &PackageManifest,
    operation_name: &wamn_package::local_operation::LocalOperation,
    compiled: &CustomDescription<'_>,
) -> Result<super::OperationDescription, GenerateError> {
    let operation = compiled.declaration;
    let operation_id = canonical_operation_identity(&manifest.package, operation_name)?;
    let grant = (operation.visibility == wamn_package::manifest::OperationVisibility::Public)
        .then(|| operation_id.clone());
    let statements = compiled
        .statements
        .iter()
        .map(|(name, statement)| {
            statement_contract(
                name.as_str(),
                &statement.path,
                sql_corpus,
                transactional,
                statement.parameters.iter().map(|value| {
                    statement_value_contract(value.name.as_str(), value.ty, value.nullable)
                }),
                statement.row.iter().map(|value| {
                    statement_value_contract(value.name.as_str(), value.ty, value.nullable)
                }),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let operation_contract = wamn_package::OperationContract {
        type_: operation.type_,
        visibility: Some(
            match operation.visibility {
                wamn_package::manifest::OperationVisibility::Public => "public",
                wamn_package::manifest::OperationVisibility::Private => "private",
            }
            .to_owned(),
        ),
        permission_token: operation.permission.clone(),
        grant,
        statements,
        label: operation.label.clone(),
        description: operation.description.clone(),
        lists: operation.lists.clone(),
        sync: operation.sync == Some(true),
        result: compiled.result.as_ref().map(|result| result.class),
        transaction: operation
            .transaction
            .map(|_| "explicit_per_input".to_owned()),
        idempotent_by: operation.idempotent_by.clone(),
        relations: operation
            .relations
            .iter()
            .map(|relation| json!(relation))
            .collect(),
        record: None,
        operation: operation_id,
    };
    let mut input = InputDeclaration {
        raw_body_bytes: operation
            .input
            .raw_body_maximum
            .map(|maximum| RawBodyInput {
                maximum,
                owner: "ingress_pre_parse".to_owned(),
                refusal: "http_413".to_owned(),
            }),
        envelope: operation.input.envelope.as_ref().map(count_contract),
        item_semantics: operation
            .input
            .envelope
            .as_ref()
            .map(|_| "per_input".to_owned()),
        line: operation.input.line.as_ref().map(count_contract),
        fields: Some(operation.input.fields.clone()),
        ..InputDeclaration::default()
    };
    if operation.feed == Some(true) {
        input.envelope = Some(CountInput {
            limit: wamn_package::manifest::CountLimitDeclaration {
                minimum: 1,
                maximum: 1,
                label: None,
                description: None,
            },
            invalid: None,
        });
        input.feed = Some(feed_contract(&PAGE_LIMIT));
    }

    Ok(super::OperationDescription {
        operation: operation_contract,
        input,
        result: compiled.result.as_deref().cloned(),
        errors: custom_operation_error_contract(catalog, compiled)?,
    })
}

fn statement_contract(
    name: &str,
    path: &str,
    sql_corpus: &super::SqlCorpus<'_>,
    transactional: &StatementTransactionality,
    binds: impl IntoIterator<Item = StatementValueContract>,
    columns: impl IntoIterator<Item = StatementValueContract>,
) -> Result<StatementContract, GenerateError> {
    let binds = binds.into_iter().collect::<Vec<_>>();
    let columns = columns.into_iter().collect::<Vec<_>>();
    if !sql_corpus.statements.contains_key(path) {
        return Err(GenerateError::for_path(
            GenerateErrorType::InvalidOperation,
            "statement is absent from the SQL corpus",
            path,
        ));
    }
    if let Some(description) = transactional.described.get(path) {
        crate::describe::validate_contract(path, description, &binds, &columns)?;
    }
    Ok(StatementContract {
        name: name.to_owned(),
        path: path.to_owned(),
        binds,
        columns,
    })
}

fn operation_row_columns(wamn_api: &WamnApi, row: &str) -> Vec<StatementValueContract> {
    wamn_api
        .operation_rows
        .iter()
        .find(|candidate| candidate.name == row)
        .expect("operation accessor row was emitted from the same operation")
        .fields
        .iter()
        .map(|field| {
            statement_value_contract(
                authored_name(&field.name),
                field.statement_type,
                field.nullable,
            )
        })
        .collect()
}

fn statement_value_contract(
    name: &str,
    ty: SqlValueType,
    nullable: bool,
) -> StatementValueContract {
    StatementValueContract {
        name: name.to_owned(),
        ty,
        nullable,
    }
}

fn custom_operation_error_contract(
    catalog: &CatalogIr,
    compiled: &CustomDescription<'_>,
) -> Result<ErrorContract, GenerateError> {
    let operation = compiled.declaration;
    let mut cases = Vec::new();
    for (literal, detail) in &compiled.refusals {
        let constraint = operation
            .constraint_errors
            .iter()
            .find_map(|(constraint, mapped)| (mapped == literal).then_some(constraint));
        let (from, automatic) = if let Some(constraint) = constraint {
            let origin =
                custom_operation_constraint_origin(catalog, operation, constraint.as_str())
                    .ok_or_else(|| {
                        GenerateError::new(
                            GenerateErrorType::InvalidOperation,
                            format!("unknown constraint {constraint} mapped to {literal}"),
                        )
                    })?;
            (one_origin(access_error_literal(origin)), None)
        } else {
            custom_operation_error_origin(operation, literal.as_str())
        };
        cases.push(ErrorCase {
            literal: literal.to_string(),
            from: Some(from),
            constraint: constraint.map(ToString::to_string),
            automatic,
            text: detail.text.clone(),
            detail: error_detail_contract(
                detail.required.clone(),
                detail.optional.clone(),
                compiled.revision,
            ),
        });
    }
    Ok(ErrorContract {
        closed: true,
        cases,
    })
}

fn custom_operation_error_origin(
    operation: &CustomOperationDeclaration,
    literal: &str,
) -> (ErrorOrigin, Option<bool>) {
    let origin = match literal {
        "invalid_input" => {
            let mut sources = vec!["malformed_input".to_owned()];
            if operation.input.envelope.is_some() {
                sources.push("envelope_count".to_owned());
            }
            if operation.input.line.is_some() {
                sources.push("line_count".to_owned());
            }
            ErrorOrigin::Many(sources)
        }
        "retry" => {
            return (
                many_origins(["serialization_failure", "connection_unavailable"]),
                Some(operation.automatic_retry.unwrap_or(false)),
            );
        }
        "timeout" => one_origin("statement_timeout"),
        "permission_denied" => one_origin("permission_denied"),
        "internal_error" => many_origins(["query_error", "undeclared_constraint"]),
        "idempotency_conflict" if operation.claims() => one_origin("changed_request"),
        _ => one_origin("transaction_invariant"),
    };
    (origin, None)
}

fn one_origin(origin: &str) -> ErrorOrigin {
    ErrorOrigin::One(origin.to_owned())
}

fn many_origins(origins: impl IntoIterator<Item = &'static str>) -> ErrorOrigin {
    ErrorOrigin::Many(origins.into_iter().map(str::to_owned).collect())
}

fn error_detail_contract(
    required: Vec<OperationErrorDetailKey>,
    optional: Vec<OperationErrorDetailKey>,
    revision: Option<SqlValueType>,
) -> ErrorDetail {
    let types = required
        .iter()
        .chain(&optional)
        .map(|&key| {
            let ty = match key {
                OperationErrorDetailKey::ExpectedRowVersion
                | OperationErrorDetailKey::ObservedRowVersion => {
                    revision.unwrap_or(SqlValueType::Int64)
                }
                _ => SqlValueType::Text,
            };
            (key, ty)
        })
        .collect();
    ErrorDetail {
        required,
        optional,
        types,
    }
}

pub(super) fn emit_operation_sql(
    sql_corpus: &mut BTreeMap<String, Vec<u8>>,
    model_name: &wamn_package::manifest::source_name::SourceName,
    validated: &ValidatedModel<'_>,
    action: CrudAction,
    facts: &ValidatedAction<'_>,
    model: &ModelDeclaration,
) -> Result<Vec<String>, GenerateError> {
    let table = validated.table;
    let key = validated.key()?;
    let operation = facts.declaration;
    let tombstoned = validated.tombstoned;
    if action == CrudAction::Query {
        if let Some(authored) = &operation.authored_sql {
            return Ok(authored
                .variants
                .iter()
                .map(|variant| variant.path.clone())
                .collect());
        }
        let variants = query_variants(operation, &model.default_sort);
        let feed = model.feed_enabled();
        let mut statements = Vec::with_capacity(variants.len() + 1);
        for (field, direction) in variants {
            statements.push((
                format!(
                    "generated/sql/{model_name}/query_{field}_{}.sql",
                    sql::direction_name(direction)
                ),
                sql::query(
                    validated,
                    key,
                    operation,
                    validated.column(field)?,
                    direction,
                    tombstoned,
                    feed,
                )?,
            ));
        }
        // The change feed is the last statement of the list read.
        if feed {
            statements.push((
                format!("generated/sql/{model_name}/{CHANGES_STATEMENT}.sql"),
                sql::changes(validated, key, operation, tombstoned)?,
            ));
        }
        let mut paths = Vec::with_capacity(statements.len());
        for (path, sql) in statements {
            let bytes = sql.into_bytes();
            if sql_corpus.insert(path.clone(), bytes).is_some() {
                return Err(GenerateError::for_path(
                    GenerateErrorType::DuplicatePath,
                    "generated SQL collides with the corpus",
                    path,
                ));
            }
            paths.push(path);
        }
        return Ok(paths);
    }

    let sql = match action {
        CrudAction::Create => sql::create(validated, model, operation)?,
        CrudAction::Get => sql::get(table, key, tombstoned),
        CrudAction::Update => sql::update(
            validated,
            key,
            facts.revision()?,
            model,
            operation,
            tombstoned,
        )?,
        CrudAction::Delete => sql::delete(table, key, facts.revision()?, facts.delete_mode()?),
        CrudAction::Query => unreachable!("query returned above"),
    };
    let name = if action == CrudAction::Create {
        CREATE_STATEMENT
    } else {
        action.as_str()
    };
    let path = format!("generated/sql/{model_name}/{name}.sql");
    let bytes = sql.into_bytes();
    if sql_corpus.insert(path.clone(), bytes).is_some() {
        return Err(GenerateError::for_path(
            GenerateErrorType::DuplicatePath,
            "generated SQL collides with the corpus",
            path,
        ));
    }
    Ok(vec![path])
}

#[expect(
    clippy::too_many_arguments,
    reason = "operation contract generation owns this complete validated context"
)]
fn describe_model_operation<'a>(
    catalog: &CatalogIr,
    sql_corpus: &super::SqlCorpus<'_>,
    transactional: &StatementTransactionality,
    manifest: &PackageManifest,
    model_name: &wamn_package::manifest::source_name::SourceName,
    model: &ModelDeclaration,
    validated: &ValidatedModel<'_>,
    key: crate::key::KeyType,
    action: CrudAction,
    facts: &'a ValidatedAction<'a>,
    wamn_api: &WamnApi,
) -> Result<(super::OperationDescription, ModelOperation<'a>), GenerateError> {
    let table = validated.table;
    let operation = facts.declaration;
    let operation_id = canonical_operation_identity(
        &manifest.package,
        &wamn_package::local_operation::LocalOperation::try_from(format!(
            "{model_name}.{}",
            action.as_str()
        ))?,
    )?;
    let accessors = wamn_api
        .accessors
        .iter()
        .filter(|accessor| accessor.operation == action)
        .collect::<Vec<_>>();
    let model_columns = table
        .columns()
        .iter()
        .map(|column| {
            statement_value_contract(column.name(), column.column_type(), column.nullable())
        })
        .collect::<Vec<_>>();
    // A public create or update succeeds with the model row, and a delete
    // with its outcome. The observed revision of an update or a delete
    // remains an SQL accessor column.
    let mut columns = if action == CrudAction::Delete {
        accessors.first().map_or_else(Vec::new, |accessor| {
            operation_row_columns(wamn_api, &accessor.row)
                .into_iter()
                .filter(|column| column.name == "outcome")
                .collect()
        })
    } else {
        model_columns.clone()
    };
    if action == CrudAction::Query && model.feed_enabled() {
        columns.retain(|column| column.name != "row_version");
        columns.push(statement_value_contract(
            "row_version",
            SqlValueType::Int64,
            false,
        ));
    }
    let statements = accessors
        .iter()
        .map(|accessor| {
            let statement_columns =
                if accessor.row == format!("{}Row", rust_type_identifier(model_name.as_str())) {
                    model_columns.clone()
                } else {
                    operation_row_columns(wamn_api, &accessor.row)
                };
            statement_contract(
                &accessor.name,
                &accessor.sql_path,
                sql_corpus,
                transactional,
                accessor.binds.iter().map(|bind| {
                    statement_value_contract(
                        authored_name(&bind.parameter),
                        bind.statement_type,
                        bind.nullable,
                    )
                }),
                statement_columns,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut record = serde_json::Map::from_iter([
        (
            "relation".to_owned(),
            json!(format!("{}.{}", model.schema, model.table)),
        ),
        ("key_field".to_owned(), json!("id")),
    ]);
    if matches!(
        action,
        CrudAction::Get | CrudAction::Update | CrudAction::Delete
    ) {
        record.insert("key_input".to_owned(), json!("id"));
    }
    // A get carries its model's revision column, which gives it a strong ETag.
    let revision_field = if action == CrudAction::Get {
        validated.revision
    } else {
        facts.revision
    };
    if let Some(revision) = revision_field {
        record.insert("revision_field".to_owned(), json!(revision.name()));
    }
    if matches!(action, CrudAction::Update | CrudAction::Delete) {
        let revision = facts.revision()?.name();
        record.insert(
            "revision_input".to_owned(),
            json!(format!("expected_{revision}")),
        );
    }
    let fields = table
        .columns()
        .iter()
        .map(|column| column.name().to_owned())
        .collect::<Vec<_>>();
    let lists = (action == CrudAction::Query).then(|| wamn_package::manifest::ListDeclaration {
        model: Some(model_name.clone()),
        key_field: vec!["id".to_owned()],
        display_field: operation.display_field.clone(),
    });
    let operation_contract = wamn_package::OperationContract {
        type_: match action {
            CrudAction::Get => wamn_package::OperationType::Get,
            CrudAction::Query => wamn_package::OperationType::Query,
            CrudAction::Create => wamn_package::OperationType::Create,
            CrudAction::Update => wamn_package::OperationType::Update,
            CrudAction::Delete => wamn_package::OperationType::Delete,
        },
        record: Some(Value::Object(record)),
        visibility: Some("public".to_owned()),
        permission_token: Some(operation.permission.clone()),
        grant: Some(operation_id.clone()),
        result: Some(operation.result),
        statements,
        transaction: Some(
            if action == CrudAction::Create {
                "explicit_per_input"
            } else {
                "implicit"
            }
            .to_owned(),
        ),
        label: operation.label.clone(),
        description: operation.description.clone(),
        lists,
        sync: false,
        relations: vec![json!(generated_relation_access(
            model, action, facts, &fields
        )?)],
        idempotent_by: (action == CrudAction::Create)
            .then_some(wamn_package::manifest::CommandIdempotence::Claim),
        operation: operation_id,
    };
    let mut input = input_contract(manifest, model, validated, key, action, facts)?;
    // A list read with a change feed takes the feed part in place of a page
    // request: the cursor a page or a previous feed read returned, and the
    // limit of the page (docs/architecture/execution.md#change-feed).
    if action == CrudAction::Query
        && model.feed_enabled()
        && let Some(limit) = &operation.limit
    {
        input.feed = Some(feed_contract(limit));
    }
    let result = crud_result_contract(
        manifest,
        model,
        validated,
        action,
        operation.result,
        &columns,
    );
    let mut refusals = super::operation_error_details(catalog, table, action, operation, model);
    let guarded_fields = operation_constraints(catalog, table, action, operation, model)
        .into_iter()
        .filter_map(|constraint| {
            let field = constraint_field(constraint, action, operation)?;
            let detail = refusals
                .get_mut(&constraint_error_code(constraint.constraint_type()))
                .expect("constraint refusal is declared");
            if !detail.required.contains(&OperationErrorDetailKey::Field)
                && !detail.optional.contains(&OperationErrorDetailKey::Field)
            {
                detail.optional.push(OperationErrorDetailKey::Field);
            }
            Some((constraint.name().to_owned(), field))
        })
        .collect();
    let facts = ModelOperation {
        result,
        refusals,
        validated: facts,
        guarded_fields,
    };
    let description = super::OperationDescription {
        operation: operation_contract,
        input,
        result: Some(facts.result.clone()),
        errors: error_contract(catalog, table, action, model, &facts),
    };
    Ok((description, facts))
}

fn model_text(model: &ModelDeclaration, column: &str) -> FieldText {
    model.field_text.get(column).cloned().unwrap_or_default()
}

/// The two text members of a model column, as contract JSON members.
/// The model whose record one column names, from its own foreign key.
///
/// A generated action reads this instead of an authored declaration, because
/// its writable field IS a model column and the catalog already states where
/// that column points. The referenced table maps back to the model that
/// declares it, so a relation with no model states nothing.
fn column_reference(
    manifest: &PackageManifest,
    table: &Table,
    column: &str,
) -> Option<(wamn_package::manifest::source_name::SourceName, String)> {
    let (schema, referenced, key) = table.constraints().iter().find_map(|constraint| {
        let ConstraintType::ForeignKey {
            columns,
            referenced_schema,
            referenced_table,
            ..
        } = constraint.constraint_type()
        else {
            return None;
        };
        // One column only: a composite key has no single value a selector
        // could hand back, and no model declares one today.
        let [pair] = &columns[..] else { return None };
        (pair.column() == column).then(|| {
            (
                referenced_schema.to_string(),
                referenced_table.to_string(),
                pair.referenced_column().to_owned(),
            )
        })
    })?;
    let (model_name, _) = manifest
        .models
        .iter()
        .find(|(_, model)| model.schema == schema && model.table == referenced)?;
    Some((model_name.clone(), key))
}

fn crud_result_contract(
    manifest: &PackageManifest,
    model: &ModelDeclaration,
    validated: &ValidatedModel<'_>,
    action: CrudAction,
    class: ResultClass,
    columns: &[StatementValueContract],
) -> CustomOperationResultDeclaration {
    let table = validated.table;
    CustomOperationResultDeclaration {
        class,
        signed_reads: BTreeMap::new(),
        fields: columns
            .iter()
            .map(|column| ContractFieldDeclaration {
                path: column.name.clone(),
                ty: column.ty,
                nullable: column.nullable,
                revision: wamn_package::manifest::Revision::Flag(
                    validated.revision.map(super::Column::name) == Some(column.name.as_str())
                        && !(action == CrudAction::Query
                            && model.feed_enabled()
                            && column.name == "row_version"),
                ),
                values: if action == CrudAction::Delete && column.name == "outcome" {
                    vec![sql::OUTCOME_DELETED.to_owned()]
                } else {
                    model
                        .enum_fields
                        .get(&column.name)
                        .cloned()
                        .unwrap_or_default()
                },
                // A generated action declares no result field, so the column's
                // own text is the only text this result can carry.
                label: model_text(model, &column.name).label,
                description: model_text(model, &column.name).description,
                // The column's own foreign key states the record it names,
                // so a table can show that record's text instead of its key.
                references: column_reference(manifest, table, &column.name).map(|(model, _)| {
                    FieldReference {
                        model,
                        narrowed_by: None,
                    }
                }),
            })
            .collect(),
    }
}

fn input_contract(
    manifest: &PackageManifest,
    model: &ModelDeclaration,
    validated: &ValidatedModel<'_>,
    key_type: crate::key::KeyType,
    action: CrudAction,
    facts: &ValidatedAction<'_>,
) -> Result<InputDeclaration, GenerateError> {
    let table = validated.table;
    let operation = facts.declaration;
    let writable = operation
        .writable_fields
        .iter()
        .map(|field| {
            let column = validated.column(field)?;
            let omitted = if action == CrudAction::Update {
                Omitted::Unchanged
            } else if super::omission_refused(column) {
                Omitted::InvalidInput
            } else {
                Omitted::PostgresDefault
            };
            Ok(WritableInput {
                field: field.clone(),
                path: writable_path(action, field),
                ty: column.column_type(),
                omitted,
                explicit_null: if column.nullable() {
                    ExplicitNull::Accepted
                } else {
                    ExplicitNull::InvalidInput
                },
                text: model_text(model, field),
                references: column_reference(manifest, table, field).map(|(model, _)| {
                    FieldReference {
                        model,
                        narrowed_by: None,
                    }
                }),
                values: operation
                    .values
                    .get(field)
                    .or_else(|| model.enum_fields.get(field))
                    .cloned(),
            })
        })
        .collect::<Result<Vec<_>, GenerateError>>()?;
    let mut server_owned = server_owned_fields(model, table);
    if action != CrudAction::Create {
        server_owned.retain(|field| *field != "id");
    }
    let mut input = InputDeclaration {
        server_owned_fields: Some(ServerOwnedInput {
            fields: server_owned.into_iter().map(str::to_owned).collect(),
            if_supplied: "invalid_input".to_owned(),
        }),
        writable_fields: Some(writable),
        ..InputDeclaration::default()
    };
    let scalar = |ty: &str| ScalarInput {
        ty: ty.to_owned(),
        required: true,
        field: None,
        revision: wamn_package::manifest::Revision::default(),
        text: FieldText::default(),
    };
    if action.changes_records() {
        input
            .scalar_inputs
            .insert("request_id".to_owned(), scalar("string"));
    }
    let generated = crate::key::database_generated(table);
    if action != CrudAction::Query && !(action == CrudAction::Create && generated) {
        input.scalar_inputs.insert(
            "id".to_owned(),
            ScalarInput {
                text: model_text(model, "id"),
                ..scalar(key_type.column_type().as_str())
            },
        );
    }
    match action {
        CrudAction::Get => {}
        CrudAction::Query => {
            let filters = operation
                .filters
                .iter()
                .map(|filter| {
                    let column = validated.column(&filter.field)?;
                    Ok(FilterInput {
                        field: filter.field.clone(),
                        ty: column.column_type(),
                        binding: filter.match_mode.into(),
                        match_mode: filter.match_mode,
                        required: filter.required,
                        default: filter.default,
                        text: model_text(model, &filter.field),
                        values: model.enum_fields.get(&filter.field).cloned(),
                    })
                })
                .collect::<Result<Vec<_>, GenerateError>>()?;
            input.filters = Some(filters);
            input.search = operation.search.as_ref().map(|search| SearchInput {
                fields: search.fields.clone(),
                binding: "text".to_owned(),
            });
            input.sort = Some(operation.sort.as_ref().map_or(
                QuerySort::DefaultOrder(()),
                |sort| {
                    QuerySort::Declared(SortInput {
                        fields: sort.fields.clone(),
                        directions: sort.directions.clone(),
                        max_fields: 1,
                    })
                },
            ));
            let pagination = facts.pagination()?;
            input.pagination = Some(PaginationInput {
                type_: "keyset".to_owned(),
                cursor: PageCursorInput {
                    version: CURSOR_VERSION,
                    payload: "canonical_compact_json".to_owned(),
                    encoding: "base64url_unpadded".to_owned(),
                    opaque: true,
                    invalid: "invalid_input".to_owned(),
                },
                default_sort: model.default_sort.clone(),
                tie_breaker: pagination.tie_breaker.clone(),
            });
            input.limit = operation.limit.as_ref().map(page_limit_contract);
            input.validation_order = Some(["cursor", "limit", "sql"].map(str::to_owned));
            input.invalid_cursor = Some("invalid_input".to_owned());
            input.invalid_limit = Some("invalid_input".to_owned());
        }
        CrudAction::Create => {
            input
                .scalar_inputs
                .insert(CREATE_KEY_FIELD.to_owned(), scalar("text"));
            input.request = Some(IdempotencyInput {
                over: if generated {
                    "writable_fields"
                } else {
                    "id_and_writable_fields"
                }
                .to_owned(),
                payload: "canonical_compact_json".to_owned(),
                changed: "idempotency_conflict".to_owned(),
            });
        }
        CrudAction::Update | CrudAction::Delete => {
            let column = facts.revision()?;
            let field = column.name();
            input.scalar_inputs.insert(
                format!("expected_{field}"),
                ScalarInput {
                    field: Some(field.to_owned()),
                    revision: wamn_package::manifest::Revision::Flag(true),
                    ..scalar(column.column_type().as_str())
                },
            );
        }
    }
    Ok(input)
}

fn feed_contract(limit: &wamn_package::manifest::LimitDeclaration) -> FeedInput {
    FeedInput {
        cursor: FeedCursorInput {
            encoding: "base64url_unpadded".to_owned(),
            opaque: true,
            invalid: "invalid_input".to_owned(),
            expired: "cursor_expired".to_owned(),
        },
        limit: page_limit_contract(limit),
    }
}

fn page_limit_contract(limit: &wamn_package::manifest::LimitDeclaration) -> PageLimitInput {
    PageLimitInput {
        default: limit.default,
        minimum: limit.minimum,
        maximum: limit.maximum,
        invalid: "invalid_input".to_owned(),
    }
}

fn error_contract(
    catalog: &CatalogIr,
    table: &Table,
    action: CrudAction,
    model: &ModelDeclaration,
    facts: &ModelOperation<'_>,
) -> ErrorContract {
    use wamn_package::manifest::AccessOperationErrorLiteral as Code;

    let revision = facts.validated.revision.map(super::Column::column_type);
    let mut cases = Vec::new();
    let mut add = |code, from, constraint: Option<&str>, automatic| {
        let detail = &facts.refusals[&code];
        let mut required = detail.required.clone();
        let mut optional = detail.optional.clone();
        if constraint.is_some_and(|name| facts.guarded_fields.contains_key(name)) {
            optional.retain(|key| *key != OperationErrorDetailKey::Field);
            if !required.contains(&OperationErrorDetailKey::Field) {
                required.insert(0, OperationErrorDetailKey::Field);
            }
        }
        cases.push(ErrorCase {
            literal: access_error_literal(code).to_owned(),
            from,
            constraint: constraint.map(str::to_owned),
            automatic,
            text: None,
            detail: error_detail_contract(required, optional, revision),
        });
    };
    add(Code::InvalidInput, None, None, None);
    add(
        Code::PermissionDenied,
        Some(one_origin("permission_denied")),
        None,
        None,
    );
    add(
        Code::Retry,
        Some(many_origins([
            "serialization_failure",
            "connection_unavailable",
        ])),
        None,
        Some(false),
    );
    add(
        Code::Timeout,
        Some(one_origin("statement_timeout")),
        None,
        None,
    );
    add(
        Code::InternalError,
        Some(one_origin("query_error")),
        None,
        None,
    );
    if matches!(
        action,
        CrudAction::Get | CrudAction::Update | CrudAction::Delete
    ) {
        add(Code::NotFound, None, None, None);
    }
    if matches!(action, CrudAction::Update | CrudAction::Delete) {
        add(Code::ConcurrencyConflict, None, None, None);
    }
    if action == CrudAction::Query && model.feed_enabled() {
        add(Code::CursorExpired, None, None, None);
    }
    if action == CrudAction::Create {
        add(
            Code::IdempotencyConflict,
            Some(one_origin("changed_request")),
            None,
            None,
        );
    }
    for constraint in
        operation_constraints(catalog, table, action, facts.validated.declaration, model)
    {
        let code = constraint_error_code(constraint.constraint_type());
        add(
            code,
            Some(one_origin(access_error_literal(code))),
            Some(constraint.name()),
            None,
        );
    }
    for exclusion in operation_exclusions(table, action, facts.validated.declaration) {
        add(
            Code::ExclusionViolation,
            Some(one_origin("exclusion_violation")),
            Some(exclusion.name()),
            None,
        );
    }
    ErrorContract {
        closed: true,
        cases,
    }
}

fn count_contract(limit: &wamn_package::manifest::CountLimitDeclaration) -> CountInput {
    CountInput {
        limit: limit.clone(),
        invalid: Some("invalid_input".to_owned()),
    }
}

/// Relations and privileges required by one generated action.
fn generated_relation_access(
    model: &ModelDeclaration,
    action: CrudAction,
    facts: &ValidatedAction<'_>,
    fields: &[String],
) -> Result<StaticSqlRelationDeclaration<wamn_package::canonical_name::CanonicalName>, GenerateError>
{
    let mut access = StaticSqlRelationDeclaration {
        schema: model.schema.clone().into(),
        table: model.table.clone().into(),
        select_fields: fields
            .iter()
            .map(|field| field.parse())
            .collect::<Result<_, _>>()?,
        insert_fields: Vec::new(),
        update_fields: Vec::new(),
        delete: false,
        lock: false,
        constraints: Vec::new(),
    };
    match action {
        CrudAction::Get | CrudAction::Query => {}
        CrudAction::Create => {
            access.insert_fields = facts
                .declaration
                .writable_fields
                .iter()
                .map(|field| field.parse())
                .collect::<Result<_, _>>()?;
            access
                .insert_fields
                .push("id".parse().expect("fixed identifier"));
            // The generated insert also writes the numbered and actor fields.
            access.insert_fields.extend(
                model
                    .number_field()
                    .map(|(field, _)| field)
                    .into_iter()
                    .chain(model.actor_fields())
                    .map(str::parse)
                    .collect::<Result<Vec<_>, _>>()?,
            );
        }
        CrudAction::Update => {
            access.update_fields = facts
                .declaration
                .writable_fields
                .iter()
                .map(|field| field.parse())
                .collect::<Result<_, _>>()?;
            access.update_fields.push(facts.revision()?.name().parse()?);
            // The generated update also fills the updated_by actor field.
            access
                .update_fields
                .extend(model.update_actor_field().map(str::parse).transpose()?);
            access.lock = true;
        }
        // A hard delete removes the row, so the relation carries
        // table-level DELETE. A tombstone delete is an UPDATE that sets
        // the two reserved marker columns, which no caller writes, so
        // the shape is column UPDATE on that pair and no DELETE.
        CrudAction::Delete => match facts.delete_mode()? {
            // Both delete statements open with the same locking read of
            // the id and the revision, so both need the read and the
            // lock that an update needs. `FOR UPDATE` is validated as the
            // UPDATE privilege, which the revision column supplies for a
            // hard delete and the marker pair supplies for a tombstone.
            DeleteMode::Hard => {
                access.update_fields.push(facts.revision()?.name().parse()?);
                access.lock = true;
                access.delete = true;
            }
            DeleteMode::Tombstone => {
                access.update_fields.extend(
                    TombstoneColumn::ALL
                        .into_iter()
                        .map(|column| column.as_str().parse().expect("fixed deletion column")),
                );
                access.lock = true;
            }
        },
    }
    for list in [
        &mut access.select_fields,
        &mut access.insert_fields,
        &mut access.update_fields,
    ] {
        list.sort();
        list.dedup();
    }
    Ok(access)
}
