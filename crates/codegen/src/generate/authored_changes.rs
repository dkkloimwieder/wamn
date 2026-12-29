//! Authored reads with changes use the generated snapshot and cursor contract.

use proc_macro2::Literal;
use quote::quote;
use std::collections::BTreeMap;
use wamn_scalar::SqlValueType;

use super::rust::projected_rust_type;
use super::rust_source::{insert_rust, rust_ident};
use super::{CatalogIr, PAGE_LIMIT, sql};
use crate::changes::refusal;
use wamn_package::local_operation::LocalOperation;
use wamn_package::manifest::{
    CustomOperationDeclaration, CustomOperationResultDeclaration, ManifestError as GenerateError,
    ManifestErrorType, rust_type_identifier,
};
use wamn_package::manifest::{
    StaticSqlFetch, StaticSqlStatementDeclaration, StaticSqlValueDeclaration, custom_artifact_stem,
};

fn value(
    name: wamn_package::manifest::source_name::SourceName,
    ty: SqlValueType,
    nullable: bool,
) -> StaticSqlValueDeclaration {
    StaticSqlValueDeclaration { name, ty, nullable }
}

#[derive(Debug)]
pub(super) struct PreparedChanges<'a> {
    pub sql: CustomOperationDeclaration,
    statement: &'a StaticSqlStatementDeclaration,
    key: &'a StaticSqlValueDeclaration,
}

/// Add the snapshot statements for one authored read.
pub(super) fn prepare_sql<'a>(
    corpus: &mut BTreeMap<String, Vec<u8>>,
    catalog: &CatalogIr,
    name: &LocalOperation,
    operation: &'a CustomOperationDeclaration,
) -> Result<Option<PreparedChanges<'a>>, GenerateError> {
    if operation.changes != Some(true) {
        return Ok(None);
    }
    let source = operation
        .changes_source
        .as_ref()
        .ok_or_else(|| refusal(name, "missing changes source"))?;
    let mut statements = operation.statements.values();
    let (Some(statement), None) = (statements.next(), statements.next()) else {
        return Err(refusal(name, "expected one authored statement"));
    };
    let bytes = corpus.get(&statement.path).ok_or_else(|| {
        GenerateError::for_path(
            ManifestErrorType::MissingAuthoredSql,
            format!("{name} changes statement is absent from the SQL corpus"),
            statement.path.as_str(),
        )
    })?;
    let text = std::str::from_utf8(bytes).map_err(|source| {
        GenerateError::with_source(
            ManifestErrorType::InvalidOperation,
            format!("{name} changes statement {} is not UTF-8", statement.path),
            source,
        )
    })?;
    let fields = statement
        .row
        .iter()
        .map(|field| field.name.to_string())
        .collect::<Vec<_>>();
    let Some([key_name]) = operation
        .lists
        .as_ref()
        .map(|lists| lists.key_field.as_slice())
    else {
        return Err(refusal(name, "lists needs exactly one key field"));
    };
    let key = statement
        .row
        .iter()
        .find(|field| &field.name == key_name)
        .ok_or_else(|| refusal(name, format!("statement has no column for key {key_name}")))?;
    let key_type = key.ty;
    let stem = custom_artifact_stem(name);
    let page_path = format!("generated/sql/{stem}/changes_page.sql");
    let changes_path = format!("generated/sql/{stem}/read_changes.sql");
    for (path, text) in [
        (&page_path, sql::authored_page(text, &fields)),
        (
            &changes_path,
            sql::authored_changes(
                catalog,
                source,
                text,
                key_name,
                &fields,
                statement.parameters.len() + 1,
            )?,
        ),
    ] {
        corpus.insert(path.clone(), text.into_bytes());
    }
    let mut prepared = operation.clone();
    prepared.statements.clear();
    let nullable = statement
        .row
        .iter()
        .map(|field| value(field.name.clone(), field.ty, true))
        .collect::<Vec<_>>();
    prepared.statements.insert(
        "changes_page".parse().expect("fixed identifier"),
        StaticSqlStatementDeclaration {
            path: page_path,
            fetch: StaticSqlFetch::BoundedList,
            parameters: statement.parameters.clone(),
            row: std::iter::once(value(
                "changes_cursor".parse().expect("fixed identifier"),
                SqlValueType::Int64,
                true,
            ))
            .chain(nullable.clone())
            .collect(),
        },
    );
    prepared.statements.insert(
        "read_changes".parse().expect("fixed identifier"),
        StaticSqlStatementDeclaration {
            path: changes_path,
            fetch: StaticSqlFetch::BoundedList,
            parameters: statement
                .parameters
                .iter()
                .cloned()
                .chain([
                    value(
                        "cursor_transaction".parse().expect("fixed identifier"),
                        SqlValueType::Int64,
                        true,
                    ),
                    value(
                        "cursor_id".parse().expect("fixed identifier"),
                        key_type,
                        true,
                    ),
                    value(
                        "changes_limit".parse().expect("fixed identifier"),
                        SqlValueType::Int64,
                        false,
                    ),
                ])
                .collect(),
            row: [
                value(
                    "changes_end".parse().expect("fixed identifier"),
                    SqlValueType::Int64,
                    true,
                ),
                value(
                    "expired".parse().expect("fixed identifier"),
                    SqlValueType::Boolean,
                    true,
                ),
                value(
                    "change_id".parse().expect("fixed identifier"),
                    key_type,
                    true,
                ),
                value(
                    "change_transaction".parse().expect("fixed identifier"),
                    SqlValueType::Int64,
                    true,
                ),
                value(
                    "present".parse().expect("fixed identifier"),
                    SqlValueType::Boolean,
                    true,
                ),
            ]
            .into_iter()
            .chain(nullable)
            .collect(),
        },
    );
    for statement in prepared.statements.values() {
        for fields in [&statement.row, &statement.parameters] {
            super::unique_fields(name, fields.iter().map(|field| field.name.as_str()))?;
        }
    }
    Ok(Some(PreparedChanges {
        sql: prepared,
        statement,
        key,
    }))
}

pub(super) fn emit(
    files: &mut BTreeMap<String, Vec<u8>>,
    manifest: &wamn_component_policy::PackageManifest,
    name: &LocalOperation,
    operation_name: (&str, &str),
    compiled: &super::operations::CustomDescription<'_>,
) -> Result<(), GenerateError> {
    let Some(changes) = compiled.changes else {
        return Ok(());
    };
    let result = compiled
        .result
        .as_deref()
        .ok_or_else(|| refusal(name, "missing compiled result"))?;
    emit_data(files, &manifest.package, name, changes, result)?;
    emit_component(
        files,
        &manifest.package.id,
        name,
        operation_name,
        changes,
        result,
    )
}

const HEADER: &str = "// @generated from the authored changes; do not edit.\n";

fn emit_data(
    files: &mut BTreeMap<String, Vec<u8>>,
    package: &wamn_package::manifest::PackageIdentity,
    name: &LocalOperation,
    changes: &PreparedChanges<'_>,
    result: &CustomOperationResultDeclaration,
) -> Result<(), GenerateError> {
    let stem = custom_artifact_stem(name);
    let statement = changes.statement;
    let key = rust_ident(changes.key.name.as_str());
    let id_type = super::data::cursor_key_type(changes.key.ty);
    let permission = wamn_package::manifest::canonical_operation_identity(package, name)?;
    let query = name.as_str();
    let permission_text = permission.as_str();
    let row_fields = result
        .fields
        .iter()
        .filter(|field| field.path != "row_version")
        .map(|field| {
            let name = rust_ident(&field.path);
            let ty = projected_rust_type(field.ty, field.nullable);
            quote!(pub #name: #ty,)
        });
    let input_fields = statement.parameters.iter().map(|field| {
        let name = rust_ident(field.name.as_str());
        let ty = super::data::request_type(field.ty);
        let ty = if field.nullable {
            quote!(Option<#ty>)
        } else {
            ty
        };
        quote!(pub #name: #ty,)
    });
    let binds = statement.parameters.iter().map(|field| {
        let path = field.name.as_str();
        let field_name = rust_ident(path);
        let input = quote!(input.#field_name);
        let parsed = if field.nullable {
            super::data::parse(field.ty, &quote!(value), path).map_or_else(
                || quote!(#input),
                |value| quote!(#input.map(|value| #value).transpose()?),
            )
        } else {
            super::data::parse(field.ty, &input, path)
                .map_or_else(|| quote!(#input), |value| quote!(#value?))
        };
        quote!(let #field_name = #parsed;)
    });
    let args = statement
        .parameters
        .iter()
        .map(|field| rust_ident(field.name.as_str()));
    let args = quote!(#(#args,)*);
    let members = result
        .fields
        .iter()
        .filter(|field| field.path != "row_version")
        .map(|field| {
            let name = rust_ident(&field.path);
            if field.nullable {
                quote!(#name: row.#name,)
            } else {
                quote!(#name: row.#name.ok_or_else(Error::internal)?,)
            }
        });
    let input = if statement.parameters.is_empty() {
        quote!(_input)
    } else {
        quote!(input)
    };
    let live_row = quote!(|row, row_version| {
        if row.#key.is_none() {
            return Ok(None);
        }
        Ok(Some(Row { #(#members)* row_version }))
    });
    let columns = super::data::change_columns();
    let include = format!("../wamn/{stem}.rs");
    let source = quote! {
        use wamn_guest::data_access::changes;
        use wamn_guest::postgres_statements::Connection;
        use super::error::{Constraints, Error};
        /// The statement accessors of the authored read.
        pub mod sql { include!(#include); }
        const QUERY: &str = #query;
        const PERMISSION: &str = #permission_text;
        #[derive(Debug)]
        pub struct Row { #(#row_fields)* pub row_version: i64 }
        #[derive(Debug)]
        pub struct Input { #(#input_fields)* }
        #[derive(Debug)]
        pub struct ChangesInput { pub cursor: Option<String>, pub limit: i64 }
        #[derive(Debug)]
        pub enum Output { Page { rows: Vec<Row>, cursor: String }, Changes(changes::id::Changes<Row, #id_type>) }
        /// Run the authored page or its changes in one statement.
        ///
        /// # Errors
        ///
        /// The operation contract refusal.
        pub async fn read(connection: &mut Connection, #input: Input, part: Option<ChangesInput>) -> Result<Output, Error> {
            #(#binds)*
            let refusal = |error| Error::from_statement(&error, &Constraints::NONE, PERMISSION);
            if let Some(part) = part {
                let (transaction, after) = changes::position::<#id_type>(QUERY, part.cursor.as_deref())?;
                let rows = sql::read_changes(connection, #args transaction, after, part.limit + 1).await.map_err(refusal)?;
                return changes::changes(QUERY, part.cursor.as_deref(), part.limit, rows, #columns, #live_row).map(Output::Changes);
            }
            let rows = sql::changes_page(connection, #args).await.map_err(refusal)?;
            let (cursor, result) = changes::page::<_, _, #id_type>(QUERY, rows, |row| row.changes_cursor, #live_row)?;
            Ok(Output::Page { rows: result, cursor })
        }
    };
    insert_rust(files, &format!("generated/data/{stem}.rs"), HEADER, source)
}

fn emit_component(
    files: &mut BTreeMap<String, Vec<u8>>,
    namespace: &wamn_package::PackageName,
    name: &LocalOperation,
    (group, local): (&str, &str),
    changes: &PreparedChanges<'_>,
    result: &CustomOperationResultDeclaration,
) -> Result<(), GenerateError> {
    let default_limit = Literal::u32_unsuffixed(PAGE_LIMIT.default);
    let stem = custom_artifact_stem(name);
    let has_enum_fields = result.fields.iter().any(|field| !field.values.is_empty());
    let namespace = rust_ident(namespace.as_str());
    let group = rust_ident(group);
    let local_module = rust_ident(local);
    let module = rust_ident(&stem);
    let ty = rust_type_identifier(local);
    let request = rust_ident(&[&ty, "Request"].concat());
    let result = rust_ident(&[&ty, "Result"].concat());
    let error = rust_ident(&[&ty, "Error"].concat());
    let page = rust_ident(&[&ty, "Page"].concat());
    let changes_result = rust_ident(&[&ty, "Changes"].concat());
    let change = rust_ident(&[&ty, "Change"].concat());
    let row = rust_ident(&[&ty, "Row"].concat());
    let inputs = changes.statement.parameters.iter().map(|field| {
        let name = rust_ident(field.name.as_str());
        let value = match (field.ty, field.nullable) {
            (SqlValueType::Json, true) => quote!(request.#name.map(|value| value.encoded_json)),
            (SqlValueType::Json, false) => quote!(request.#name.encoded_json),
            _ => quote!(request.#name),
        };
        quote!(#name: #value,)
    });
    let id = if changes.key.ty == SqlValueType::Uuid {
        quote!(change.id.0)
    } else {
        quote!(change.id)
    };
    let row = quote!(operation::row!(row, contract::#row));
    let (page_rows, change_rows) = if has_enum_fields {
        (
            quote!(rows.into_iter().map(|row| Ok(#row)).collect::<Result<_, contract::#error>>()?),
            quote!(changes.rows.into_iter().map(|change| Ok(contract::#change {
                id: #id,
                row_version: change.row_version,
                data: change.data.map(|row| Ok(#row)).transpose()?,
            })).collect::<Result<_, contract::#error>>()?),
        )
    } else {
        (
            quote!(rows.into_iter().map(|row| #row).collect()),
            quote!(changes.rows.into_iter().map(|change| contract::#change {
                id: #id,
                row_version: change.row_version,
                data: change.data.map(|row| #row),
            }).collect()),
        )
    };
    let include = format!("../wit/{stem}_operation.rs");
    let source = quote! {
        use super::data::#module as model;
        use wamn_guest::postgres_statements::Connection;
        use crate::exports::#namespace::#group::#local_module as contract;
        pub(crate) mod operation { use super::contract; include!(#include); }
        pub(crate) async fn handle(connection: &mut Connection, request: contract::#request) -> Result<contract::#result, contract::#error> {
            let input = model::Input { #(#inputs)* };
            let part = request.changes.map(|part| model::ChangesInput { cursor: part.cursor, limit: i64::from(part.limit.unwrap_or(#default_limit)) });
            let output = model::read(connection, input, part).await.map_err(|error| operation::map_error(error.literal(), |key| error.detail(key)))?;
            Ok(match output {
                model::Output::Page { rows, cursor } => contract::#result::Page(contract::#page { item: #page_rows, next_cursor: None, cursor }),
                model::Output::Changes(changes) => contract::#result::Changes(contract::#changes_result { rows: #change_rows, next_cursor: changes.next_cursor, complete: changes.complete }),
            })
        }
        operation::export_operation!(crate::Component, contract, crate::wamn::node::types, Connection::new(), handle, operation);
    };
    insert_rust(
        files,
        &format!("generated/component/{stem}.rs"),
        HEADER,
        source,
    )
}
