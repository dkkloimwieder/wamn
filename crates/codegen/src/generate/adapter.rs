//! Generate Rust adapters for model and custom operations.

use proc_macro2::{Ident, Literal, TokenStream};
use quote::quote;

use super::client_fields::{FieldIr, FieldType};
use super::operations::{CustomDescription, ModelDescription, ModelOperation, ModelShape};
use super::rust_source::{insert_rust, rust_ident};
use super::typed_exports::{emit_error_mapper, emit_export_adapter, emit_row_adapter};
use super::wit::{crud_is_keyed, custom_is_keyed, detail_name};
use super::{BTreeMap, PAGE_LIMIT};
use wamn_package::manifest::ENVELOPE;
use wamn_package::manifest::ManifestError as GenerateError;
use wamn_package::manifest::{
    AccessOperationErrorLiteral, ContractFieldDeclaration, CrudAction, OperationDeclaration,
    OperationErrorDetailDeclaration, OperationErrorDetailKey, rust_type_identifier,
};
use wamn_package::schema::FilterMatch;
use wamn_scalar::SqlValueType;

const HEADER: &str = "// @generated from operation declarations; do not edit.\n";

pub(super) fn emit_model_adapters(
    files: &mut BTreeMap<String, Vec<u8>>,
    compiled: &ModelDescription<'_>,
) -> Result<(), GenerateError> {
    let model_name = compiled.name;
    for (action, facts) in &compiled.operations {
        insert_rust(
            files,
            &format!(
                "generated/wit/{model_name}_{}_operation.rs",
                action.as_str()
            ),
            HEADER,
            emit_model_export(*action, compiled, facts)?,
        )?;
    }
    Ok(())
}

pub(super) fn emit_custom_adapter(
    files: &mut BTreeMap<String, Vec<u8>>,
    group: &str,
    local_name: &str,
    compiled: &CustomDescription<'_>,
) -> Result<(), GenerateError> {
    let Some(result) = &compiled.result else {
        return Ok(());
    };
    insert_rust(
        files,
        &format!("generated/wit/{group}_{local_name}_operation.rs"),
        HEADER,
        emit_custom_export(local_name, compiled, result),
    )
}

fn emit_model_export(
    action: CrudAction,
    compiled: &ModelDescription<'_>,
    facts: &ModelOperation<'_>,
) -> Result<TokenStream, GenerateError> {
    let name = rust_type_identifier(action.as_str());
    let mut source = TokenStream::new();
    let validation = emit_crud_validation(
        action,
        &compiled.shape,
        facts.validated.declaration,
        &facts.result.fields,
        compiled.min_lengths,
    )?;
    if !validation.is_empty() || action == CrudAction::Query {
        source.extend(invalid_detail(
            &facts.refusals[&AccessOperationErrorLiteral::InvalidInput],
        ));
    }
    let request = rust_ident(&[&name, "Request"].concat());
    source.extend(emit_normalizer(
        &request,
        &quote!(contract::InvalidInputDetail),
        &validation,
    ));
    if action == CrudAction::Query {
        source.extend(emit_query_limit(compiled.changes, &facts.refusals));
        source.extend(query_export());
    } else {
        source.extend(support());
        let item = rust_ident(&[&name, "Item"].concat());
        source.extend(export_prelude(
            &item,
            ENVELOPE.minimum,
            ENVELOPE.maximum,
            crud_is_keyed(action),
            true,
        ));
        source.extend(emit_handler(&name, crud_is_keyed(action), true));
        source.extend(emit_export_adapter(&name, action.changes_records(), true));
    }
    source.extend(emit_row_adapter(
        facts
            .result
            .fields
            .iter()
            .map(|f| (f.path.as_str(), f.ty, f.nullable, None)),
        false,
    ));
    source.extend(emit_error_mapper(
        &[&name, "Error"].concat(),
        facts
            .refusals
            .iter()
            .map(|(code, detail)| (code.as_str(), detail)),
        facts.validated.revision.map(super::Column::column_type),
        &facts.guarded_fields,
        false,
    ));
    Ok(source)
}

fn support() -> TokenStream {
    quote! {
        pub(crate) use wamn_guest::data_access::InputError;
    }
}

fn scalar_refusal(ty: SqlValueType, value: &TokenStream) -> Option<TokenStream> {
    match ty {
        SqlValueType::Json => Some(quote! {
            wamn_guest::data_access::scalar::json(&(#value).encoded_json)
                .map(|parsed| { (#value).encoded_json = parsed.0; }).is_err()
        }),
        SqlValueType::Uuid | SqlValueType::Numeric | SqlValueType::Timestamptz => {
            let parser = rust_ident(ty.as_str());
            Some(quote! {
                wamn_guest::data_access::scalar::#parser(#value)
                    .map(|parsed| { *#value = parsed.0; }).is_err()
            })
        }
        SqlValueType::Boolean
        | SqlValueType::Int32
        | SqlValueType::Int64
        | SqlValueType::Float64
        | SqlValueType::Text
        | SqlValueType::Bytes => None,
    }
}

fn emit_query_limit(
    changes: bool,
    details: &BTreeMap<AccessOperationErrorLiteral, OperationErrorDetailDeclaration>,
) -> TokenStream {
    let optional = &details[&AccessOperationErrorLiteral::InvalidInput].optional;
    let minimum_text = PAGE_LIMIT.minimum.to_string();
    let maximum_text = PAGE_LIMIT.maximum.to_string();
    let default = Literal::u32_unsuffixed(PAGE_LIMIT.default);
    let minimum = Literal::u32_unsuffixed(PAGE_LIMIT.minimum);
    let maximum = Literal::u32_unsuffixed(PAGE_LIMIT.maximum);
    let min_detail = optional
        .contains(&OperationErrorDetailKey::Minimum)
        .then(|| quote!(detail.minimum = Some(#minimum_text.to_owned());));
    let max_detail = optional
        .contains(&OperationErrorDetailKey::Maximum)
        .then(|| quote!(detail.maximum = Some(#maximum_text.to_owned());));
    let observed = optional
        .contains(&OperationErrorDetailKey::Observed)
        .then(|| quote!(detail.observed = Some(limit.to_string());));
    let mutable =
        (min_detail.is_some() || max_detail.is_some() || observed.is_some()).then(|| quote!(mut));
    let validate = |access: TokenStream, path: &str| {
        quote! {
            let limit = *#access.get_or_insert(#default);
            if !(#minimum..=#maximum).contains(&limit) {
                let #mutable detail = invalid(#path);
                #min_detail #max_detail #observed
                return Err(detail);
            }
        }
    };
    let page = validate(quote!(request.limit), "limit");
    let changes = changes.then(|| {
        let validation = validate(quote!(changes.limit), "changes.limit");
        quote!(if let Some(changes) = &mut request.changes { #validation })
    });
    quote! {
        fn limit(request: &mut contract::QueryRequest) -> Result<(), contract::InvalidInputDetail> {
            #page #changes
            Ok(())
        }
    }
}

fn query_export() -> TokenStream {
    quote! {
        pub(crate) async fn run<S, F>(
            request: Result<contract::QueryRequest, contract::InvalidInputDetail>,
            state: &mut S,
            handler: F,
        ) -> Result<contract::QueryResult, contract::QueryError>
        where
            F: AsyncFnMut(&mut S, contract::QueryRequest) -> Result<contract::QueryResult, contract::QueryError>,
        {
            wamn_guest::data_access::operation::call(request, state, |request| normalize(request).and_then(|()| limit(request)), contract::QueryError::InvalidInput, handler).await
        }
        pub(crate) type Input = contract::QueryRequest;
        pub(crate) type Output = contract::QueryOutcome;
        pub(crate) use wamn_guest::export_query as export_operation;
    }
}

fn emit_mutation_validation(
    table: &ModelShape<'_>,
    operation: &OperationDeclaration,
    fields: &[ContractFieldDeclaration],
    min_lengths: &BTreeMap<String, u32>,
    create: bool,
) -> Result<TokenStream, GenerateError> {
    let mut source = TokenStream::new();
    for field in &operation.writable_fields {
        let column = table.column(field)?;
        let name = rust_ident(field);
        let (access, path) = if create {
            (quote!(request.#name), field.to_owned())
        } else {
            (quote!(request.change.#name), ["change.", field].concat())
        };
        if create && super::omission_refused(column) {
            source.extend(quote!(if #access.is_none() { return Err(invalid(#path)); }));
        }
        if !column.nullable() {
            source.extend(quote!(if matches!(#access, Some(None)) { return Err(invalid(#path)); }));
        }
        let values = operation.values.get(field).map_or_else(
            || {
                fields
                    .iter()
                    .find(|item| item.path == *field)
                    .map_or(&[][..], |item| item.values.as_slice())
            },
            Vec::as_slice,
        );
        let mut conditions = Vec::new();
        if let Some(condition) = scalar_refusal(column.column_type(), &quote!(value)) {
            conditions.push(condition);
        }
        if !values.is_empty() {
            conditions.push(quote!(![#(#values),*].contains(&value.as_str())));
        }
        if let Some(&minimum) = min_lengths.get(field) {
            let minimum = Literal::u32_unsuffixed(minimum);
            conditions.push(quote!(value.trim().chars().count() < #minimum));
        }
        let mut conditions = conditions.into_iter();
        if let Some(first) = conditions.next() {
            source.extend(quote! {
                if let Some(Some(value)) = &mut #access && (#first #(|| #conditions)*) {
                    return Err(invalid(#path));
                }
            });
        }
    }
    Ok(source)
}

fn emit_crud_validation(
    action: CrudAction,
    table: &ModelShape<'_>,
    operation: &OperationDeclaration,
    fields: &[ContractFieldDeclaration],
    min_lengths: &BTreeMap<String, u32>,
) -> Result<TokenStream, GenerateError> {
    let mut body = TokenStream::new();
    if (matches!(
        action,
        CrudAction::Get | CrudAction::Update | CrudAction::Delete
    ) || (action == CrudAction::Create && !table.generated_id))
        && table.key == crate::key::KeyType::Uuid
    {
        body.extend(quote! {
            request.id = wamn_guest::data_access::scalar::uuid(&request.id)
                .map_err(|_| invalid("id"))?.0;
        });
    }
    if matches!(action, CrudAction::Create | CrudAction::Update) {
        body.extend(emit_mutation_validation(
            table,
            operation,
            fields,
            min_lengths,
            action == CrudAction::Create,
        )?);
    }
    if action == CrudAction::Query {
        for filter in &operation.filters {
            let column = table.column(&filter.field)?;
            let name = rust_ident(&filter.field);
            let path = ["filter.", &filter.field].concat();
            if let Some(condition) = scalar_refusal(column.column_type(), &quote!(value)) {
                if filter.match_mode.takes_list() {
                    body.extend(quote! {
                        if let Some(values) = &mut request.#name {
                            for value in values { if #condition { return Err(invalid(#path)); } }
                        }
                    });
                } else if filter.match_mode == FilterMatch::Range {
                    body.extend(quote! {
                        if let Some(range) = &mut request.#name {
                            for value in [&mut range.min, &mut range.max].into_iter().flatten() {
                                if #condition { return Err(invalid(#path)); }
                            }
                        }
                    });
                }
            }
            let values = fields
                .iter()
                .find(|item| item.path == filter.field)
                .map_or(&[][..], |item| item.values.as_slice());
            if !values.is_empty() && filter.match_mode.takes_list() {
                body.extend(quote! {
                    if let Some(values) = &request.#name {
                        for value in values {
                            if ![#(#values),*].contains(&value.as_str()) { return Err(invalid(#path)); }
                        }
                    }
                });
            }
        }
    }
    Ok(body)
}

fn emit_normalizer(request: &Ident, error: &TokenStream, validation: &TokenStream) -> TokenStream {
    let (parameter, lint) = if validation.is_empty() {
        (
            quote!(_request),
            quote!(#[allow(clippy::unnecessary_wraps, reason = "dispatch expects the same result type for every request")]),
        )
    } else {
        (quote!(request), TokenStream::new())
    };
    quote! {
        #lint
        pub(crate) fn normalize(#parameter: &mut contract::#request) -> Result<(), #error> {
            #validation
            Ok(())
        }
    }
}

fn invalid_detail(detail: &OperationErrorDetailDeclaration) -> TokenStream {
    let required = detail
        .required
        .contains(&OperationErrorDetailKey::Field)
        .then(|| quote!(field: field.to_owned(),));
    let optional = detail
        .optional
        .iter()
        .map(|key| rust_ident(detail_name(*key)));
    quote! {
        fn invalid(field: &str) -> contract::InvalidInputDetail {
            contract::InvalidInputDetail { #required #(#optional: None,)* }
        }
    }
}

fn emit_handler(type_name: &str, keyed: bool, generated_export: bool) -> TokenStream {
    let (key, correlation, outcome_members) = if keyed {
        (
            quote!(item.request_id),
            quote!(request_id),
            quote!(request_id, outcome),
        )
    } else {
        (quote!(()), quote!(()), quote!(outcome))
    };
    let item = rust_ident(&[type_name, "Item"].concat());
    let outcome = rust_ident(&[type_name, "Outcome"].concat());
    let request = rust_ident(&[type_name, "Request"].concat());
    let result = rust_ident(&[type_name, "Result"].concat());
    let error = rust_ident(&[type_name, "Error"].concat());
    let optional = (!generated_export).then(|| {
        quote!(
            #[allow(dead_code, reason = "authored exports can dispatch requests directly")]
        )
    });
    quote! {
        #optional
        pub(crate) async fn run<S, F>(input: Vec<contract::#item>, state: &mut S, handler: F) -> Vec<contract::#outcome>
        where
            F: AsyncFnMut(&mut S, contract::#request) -> Result<contract::#result, contract::#error>,
        {
            wamn_guest::data_access::operation::dispatch(input.into_iter().map(|item| (#key, item.input)), state, normalize, contract::#error::InvalidInput, handler)
                .await.into_iter().map(|(#correlation, outcome)| contract::#outcome { #outcome_members })
                .collect()
        }
    }
}

fn export_prelude(
    item: &Ident,
    minimum: u32,
    maximum: u32,
    keyed: bool,
    generated_export: bool,
) -> TokenStream {
    let minimum = Literal::u32_unsuffixed(minimum);
    let maximum = Literal::u32_unsuffixed(maximum);
    let correlations = if keyed {
        quote!(input.iter().map(|item| item.request_id.as_str()))
    } else {
        quote!(std::iter::empty())
    };
    let optional = (!generated_export).then(|| {
        quote!(
            #[allow(dead_code, reason = "authored exports can validate the envelope directly")]
        )
    });
    quote! {
        #optional
        pub(crate) fn validate(input: &[contract::#item]) -> Result<(), InputError> {
            wamn_guest::data_access::operation::validate_envelope(input.len(), #minimum..=#maximum, #correlations)
        }
    }
}

fn emit_custom_export(
    local_name: &str,
    compiled: &CustomDescription<'_>,
    result: &wamn_package::manifest::CustomOperationResultDeclaration,
) -> TokenStream {
    let operation = compiled.declaration;
    let name = rust_type_identifier(local_name);
    let request = rust_ident(&[&name, "Request"].concat());
    let mut source = support();
    let generated_export = operation.changes == Some(true);
    let mut validation = emit_tree_validation(
        compiled.request_fields(),
        &quote!(request),
        None,
        compiled.nested_options,
    );
    let (min, max) = if generated_export {
        (1, 1)
    } else {
        operation
            .input
            .envelope
            .as_ref()
            .map_or((ENVELOPE.minimum, ENVELOPE.maximum), |bounds| {
                (bounds.minimum, bounds.maximum)
            })
    };
    let item = rust_ident(&[&name, "Item"].concat());
    source.extend(export_prelude(
        &item,
        min,
        max,
        custom_is_keyed(operation),
        generated_export,
    ));
    validation.extend(custom_limits(compiled));
    if !validation.is_empty() {
        source.extend(invalid_detail(&compiled.refusals["invalid_input"]));
    }
    source.extend(emit_normalizer(
        &request,
        &quote!(contract::InvalidInputDetail),
        &validation,
    ));
    source.extend(emit_handler(
        &name,
        custom_is_keyed(operation),
        generated_export,
    ));
    let error_name = [&name, "Error"].concat();
    source.extend(emit_row_adapter(
        result.fields.iter().map(|field| {
            let enum_error =
                (generated_export && !field.values.is_empty()).then_some(error_name.as_str());
            (field.path.as_str(), field.ty, field.nullable, enum_error)
        }),
        generated_export,
    ));
    source.extend(emit_error_mapper(
        &error_name,
        compiled
            .refusals
            .iter()
            .map(|(code, detail)| (code.as_str(), detail)),
        compiled.revision,
        &BTreeMap::new(),
        generated_export,
    ));
    source.extend(emit_export_adapter(
        &name,
        operation.begins_host_transaction() && !operation.statements.is_empty(),
        generated_export,
    ));
    source
}

fn custom_limits(compiled: &CustomDescription<'_>) -> TokenStream {
    let operation = compiled.declaration;
    let mut source = TokenStream::new();
    let minimum = Literal::u32_unsuffixed(PAGE_LIMIT.minimum);
    let maximum = Literal::u32_unsuffixed(PAGE_LIMIT.maximum);
    let default = Literal::u32_unsuffixed(PAGE_LIMIT.default);
    if operation.lists.is_some()
        && let Some(field) = compiled
            .request_fields()
            .iter()
            .find(|field| field.path == "limit" || field.path == "value.limit")
        && matches!(
            field.ty,
            FieldType::Scalar(SqlValueType::Int32 | SqlValueType::Int64)
        )
    {
        let check = if !field.nullable {
            quote!(!(#minimum..=#maximum).contains(&request.limit))
        } else if compiled.nested_options.contains(&field.path) {
            quote!(
                matches!(request.limit, Some(Some(limit)) if !(#minimum..=#maximum).contains(&limit))
            )
        } else {
            quote!(
                request
                    .limit
                    .is_some_and(|limit| !(#minimum..=#maximum).contains(&limit))
            )
        };
        source.extend(quote!(if #check { return Err(invalid("limit")); }));
    }
    if operation.changes == Some(true) {
        source.extend(quote! {
            if let Some(part) = &mut request.changes {
                let limit = *part.limit.get_or_insert(#default);
                if !(#minimum..=#maximum).contains(&limit) { return Err(invalid("changes.limit")); }
            }
        });
    }
    source
}

fn emit_tree_validation(
    fields: &[FieldIr],
    access: &TokenStream,
    array_path: Option<&str>,
    nested_options: &[String],
) -> TokenStream {
    let mut source = TokenStream::new();
    for field in fields.iter().filter(|field| field.path != "request_id") {
        let path = &field.path;
        let field_access = if array_path == Some(path.as_str()) {
            quote!(*#access)
        } else {
            let member = rust_ident(
                path.rsplit('.')
                    .next()
                    .expect("declared field has a member")
                    .trim_end_matches("[]"),
            );
            quote!(#access.#member)
        };
        if !field.children.is_empty() {
            if field.ty == FieldType::Array {
                if let Some(minimum) = field.minimum {
                    let check = if minimum == 1 {
                        quote!(#field_access.is_empty())
                    } else {
                        let minimum = Literal::u64_unsuffixed(minimum);
                        quote!(#field_access.len() < #minimum)
                    };
                    source.extend(quote!(if #check { return Err(invalid(#path)); }));
                }
                if let Some(maximum) = field.maximum {
                    let maximum = Literal::u64_unsuffixed(maximum);
                    source.extend(
                        quote!(if #field_access.len() > #maximum { return Err(invalid(#path)); }),
                    );
                }
                let children = emit_tree_validation(
                    &field.children,
                    &quote!(value),
                    Some(path),
                    nested_options,
                );
                if !children.is_empty() {
                    source.extend(quote!(for value in &mut #field_access { #children }));
                }
            } else {
                source.extend(emit_tree_validation(
                    &field.children,
                    &field_access,
                    None,
                    nested_options,
                ));
            }
            continue;
        }
        let FieldType::Scalar(ty) = field.ty else {
            continue;
        };
        let Some(condition) = scalar_refusal(ty, &quote!(value)) else {
            continue;
        };
        if field.nullable {
            let pattern = if nested_options.contains(path) {
                quote!(Some(Some(value)))
            } else {
                quote!(Some(value))
            };
            source.extend(quote! {
                if let #pattern = &mut #field_access && (#condition) { return Err(invalid(#path)); }
            });
        } else {
            source.extend(quote! {
                {
                    let value = &mut #field_access;
                    if #condition { return Err(invalid(#path)); }
                }
            });
        }
    }
    source
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf, process::Command};

    use super::super::publication::COMPONENTS;
    use super::super::sql_layout_tests::{compile_guest_source, guest_artifacts};
    use super::super::{
        GenerationInput, StatementTransactionality, generate_described, sql_corpus,
    };
    use crate::authored_wit::{DEPS, Sources};
    use serde_json::json;
    use wamn_package::manifest::AuthoredManifest;
    use wamn_package::manifest::deploy::CompiledComponentDeclaration;
    use wamn_schema::ir::CatalogIr;

    #[test]
    fn authored_adapter_preserves_absent_null_and_value() {
        let root = tempfile::tempdir().unwrap();
        let wit = PathBuf::from(DEPS).join("sample-entity/custom.wit");
        let path = root.path().join(&wit);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let authored = r"
            interface update {
                use wamn:node/types@0.2.0.{node-context, node-error};
                type uuid = string;
                type nullable-id = option<uuid>;
                record update-request {
                    id: option<nullable-id>,
                    ids: list<option<nullable-id>>,
                    owner: option<uuid>,
                    payload: option<option<list<u8>>>,
                }
                type update-result = update-request;
                record invalid-input-detail { field: string }
                record update-item { request-id: string, input: result<update-request, invalid-input-detail> }
                variant update-error { invalid-input(invalid-input-detail), internal-error }
                record update-outcome { request-id: string, outcome: result<update-result, update-error> }
                run: async func(ctx: node-context, input: list<update-item>) -> result<list<update-outcome>, node-error>;
            }
            ";
        let mut manifest: AuthoredManifest = serde_json::from_value(json!({
            "package": {"id": "sample", "version": "1.0.0"},
            "models": {}, "connections": {}, "components": {"entity": {}},
            "custom_operations": {"entity.update": {
                "type": "command", "idempotent_by":"stateless", "visibility": "private", "input": {}
            }}
        }))
        .unwrap();
        let read_with_changes = r"
            interface update {
                use wamn:node/types@0.2.0.{node-context, node-error};
                record changes-input { cursor: option<string>, limit: option<u32> }
                record update-request { changes: option<changes-input> }
                record invalid-input-detail { field: string }
                record update-item { input: result<update-request, invalid-input-detail> }
                record update-row { value: option<option<option<string>>> }
                record update-page { item: list<update-row> }
                variant update-result { page(update-page) }
                variant update-error { invalid-input(invalid-input-detail) }
                record update-outcome { outcome: result<update-result, update-error> }
                run: async func(ctx: node-context, input: list<update-item>) -> result<list<update-outcome>, node-error>;
            }
            ";
        let mut read_manifest = manifest.clone();
        let read = read_manifest
            .custom_operations
            .get_mut("entity.update")
            .unwrap();
        read.type_ = wamn_package::OperationType::Projection;
        read.idempotent_by = None;
        read.changes = Some(true);
        for (member, with_nested_option) in [
            (
                "limit: option<u32>",
                "limit: option<u32>, extra: option<option<string>>",
            ),
            (
                "input: result<update-request, invalid-input-detail>",
                "input: result<update-request, invalid-input-detail>, extra: option<option<string>>",
            ),
        ] {
            fs::write(&path, read_with_changes.replace(member, with_nested_option)).unwrap();
            assert!(
                Sources::read(
                    root.path(),
                    std::slice::from_ref(&wit),
                    &mut read_manifest.clone()
                )
                .is_err()
            );
        }
        fs::write(&path, read_with_changes).unwrap();
        Sources::read(root.path(), std::slice::from_ref(&wit), &mut read_manifest).unwrap();

        fs::write(
            &path,
            authored.replace(
                "id: option<nullable-id>",
                "invalid-depth: option<option<nullable-id>>",
            ),
        )
        .unwrap();
        assert!(
            Sources::read(
                root.path(),
                std::slice::from_ref(&wit),
                &mut manifest.clone(),
            )
            .is_err()
        );
        fs::write(path, authored).unwrap();
        let wit = Sources::read(root.path(), &[wit], &mut manifest).unwrap();
        let manifest = manifest
            .into_described(|_, _, _, _| -> Result<_, ()> { unreachable!() })
            .unwrap();
        let catalog = CatalogIr::new(Vec::new());
        let transactionality = StatementTransactionality::default();
        let input = GenerationInput::new(&catalog, &[], &transactionality).with_authored_wit(&wit);
        let corpus = sql_corpus(&input, &manifest).unwrap();
        let package = generate_described(&input, &manifest, &corpus).unwrap();
        let components: BTreeMap<String, CompiledComponentDeclaration> = serde_json::from_slice(
            package
                .files()
                .iter()
                .find(|file| file.path() == COMPONENTS)
                .unwrap()
                .bytes(),
        )
        .unwrap();
        let (_, operation) = components["entity"].operations.first_key_value().unwrap();
        let mut compiler = boon::Compiler::new();
        compiler
            .add_resource(
                "mem://input.json",
                operation.input_ports[0].schema["items"]["properties"]["value"].clone(),
            )
            .unwrap();
        compiler
            .add_resource(
                "mem://output.json",
                operation.output_ports[0].schema["items"]["oneOf"][0]["properties"]["value"]
                    .clone(),
            )
            .unwrap();
        let mut schemas = boon::Schemas::new();
        let input_schema = compiler.compile("mem://input.json", &mut schemas).unwrap();
        assert!(
            schemas
                .validate(&json!({"ids": [null]}), input_schema)
                .is_ok()
        );
        assert!(
            schemas
                .validate(
                    &json!({"id": null, "ids": [], "payload": null}),
                    input_schema
                )
                .is_ok()
        );
        assert!(
            schemas
                .validate(&json!({"ids": [], "payload": [42]}), input_schema)
                .is_ok()
        );
        assert!(schemas.validate(&json!({}), input_schema).is_err());
        let output_schema = compiler.compile("mem://output.json", &mut schemas).unwrap();
        let mut output = json!({"id": null, "ids": [], "payload": null});
        assert!(schemas.validate(&output, output_schema).is_err());
        output["owner"] = json!(null);
        assert!(schemas.validate(&output, output_schema).is_ok());
        fs::write(
            root.path().join("adapter.rs"),
            package
                .files()
                .iter()
                .find(|file| file.path() == "generated/wit/entity_update_operation.rs")
                .unwrap()
                .bytes(),
        )
        .unwrap();

        let source = root.path().join("authored_optional_input.rs");
        fs::write(
            &source,
            r#"
            mod contract {
                #[derive(Debug)]
                pub struct InvalidInputDetail { pub field: String }
                pub struct UpdateItem { pub request_id: String, pub input: Result<UpdateRequest, InvalidInputDetail> }
                pub type UpdateResult = UpdateRequest;
                pub enum UpdateError { InvalidInput(InvalidInputDetail), InternalError }
                pub struct UpdateOutcome { pub request_id: String, pub outcome: Result<UpdateResult, UpdateError> }
                pub struct UpdateRequest {
                    pub id: Option<Option<String>>,
                    pub ids: Vec<Option<Option<String>>>,
                    pub owner: Option<String>,
                    pub payload: Option<Option<Vec<u8>>>,
                }
            }
            mod operation {
                use super::contract;
                include!("adapter.rs");
            }
            #[test]
            fn normalize() {
                let id = "123e4567-e89b-12d3-a456-426614174000";
                for (input, expected, payload) in [
                    (None, None, None),
                    (Some(None), Some(None), Some(None)),
                    (Some(Some(id.to_ascii_uppercase())), Some(Some(id.to_owned())), Some(Some(vec![42]))),
                ] {
                    let mut request = contract::UpdateRequest {
                        id: input.clone(),
                        ids: vec![input],
                        owner: Some(id.to_ascii_uppercase()),
                        payload: payload.clone(),
                    };
                    operation::normalize(&mut request).unwrap();
                    assert_eq!(request.id, expected);
                    assert_eq!(request.ids, [expected]);
                    assert_eq!(request.owner.as_deref(), Some(id));
                    assert_eq!(request.payload, payload);
                }
            }
            "#,
        )
        .unwrap();
        let (libraries, dependencies) = guest_artifacts(&[("wamn_guest", None)]);
        compile_guest_source(&source, &libraries, &dependencies, &["--test"]);
        let output = Command::new(root.path().join("authored_optional_input"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "generated adapter test failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
