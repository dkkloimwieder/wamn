//! Generated data functions.
//!
//! Each model with generated operations gets `generated/data/<model>.rs`, with
//! one `pub async fn` for each operation. A function takes the request values
//! the typed export already validated, parses each into its one spelling,
//! runs the generated statement, and answers the contract's row or refusal.
//! The shared data support owns the refusal type. The package gets one
//! `generated/data/mod.rs` that the data crate includes.

use std::collections::BTreeMap;

use proc_macro2::{Ident, TokenStream};
use quote::quote;
use wamn_scalar::SqlValueType;

use super::rust::changes_record_name;
use super::rust_source::{insert_rust, rust_ident};
use super::{AccessorBind, WamnApi, query_variants, sql};
use crate::key::KeyType;
use wamn_component_policy::PackageManifest;
use wamn_package::manifest::{CrudAction, OperationDeclaration, SortKey, rust_type_identifier};
use wamn_package::manifest::{ManifestError as GenerateError, ManifestErrorType};
use wamn_package::schema::FilterMatch;

const HEADER: &str = "// @generated from the package manifest and migration IR; do not edit.\n\n";

/// The Rust type a request carries for this column.
pub(super) fn request_type(ty: SqlValueType) -> TokenStream {
    match ty {
        SqlValueType::Boolean => quote!(bool),
        SqlValueType::Int32 => quote!(i32),
        SqlValueType::Int64 => quote!(i64),
        SqlValueType::Float64 => quote!(f64),
        SqlValueType::Bytes => quote!(Vec<u8>),
        _ => quote!(String),
    }
}

/// Parse a request value when the statement uses a different Rust type.
pub(super) fn parse(ty: SqlValueType, value: &TokenStream, path: &str) -> Option<TokenStream> {
    let parser = match ty {
        SqlValueType::Uuid => quote!(uuid),
        SqlValueType::Timestamptz => quote!(timestamptz),
        SqlValueType::Numeric => quote!(numeric),
        SqlValueType::Json => quote!(json),
        _ => return None,
    };
    Some(
        quote!(wamn_guest::data_access::scalar::#parser(&#value).map_err(|_| Error::invalid(#path))),
    )
}

/// The Rust type a cursor carries for a sort field.
pub(super) fn cursor_key_type(ty: SqlValueType) -> TokenStream {
    match ty {
        SqlValueType::Float64 | SqlValueType::Bytes | SqlValueType::Json => {
            unreachable!("query validation admits only cursor key types as sort fields")
        }
        _ => super::rust::projected_rust_type(ty, false),
    }
}

fn widen(ty: SqlValueType, value: TokenStream) -> TokenStream {
    if ty == SqlValueType::Int32 {
        quote!(i64::from(#value))
    } else {
        value
    }
}

fn permission_constant(action: CrudAction) -> Ident {
    rust_ident(&[&action.as_str().to_ascii_uppercase(), "_OPERATION"].concat())
}

fn constraints(action: CrudAction) -> TokenStream {
    let action = action.as_str().to_ascii_uppercase();
    let unique = rust_ident(&[&action, "_UNIQUE_CONSTRAINTS"].concat());
    let foreign_key = rust_ident(&[&action, "_FOREIGN_KEY_CONSTRAINTS"].concat());
    let check = rust_ident(&[&action, "_CHECK_CONSTRAINTS"].concat());
    let exclusion = rust_ident(&[&action, "_EXCLUSION_CONSTRAINTS"].concat());
    quote! {
        Constraints {
            unique: sql::#unique, foreign_key: sql::#foreign_key,
            check: sql::#check, exclusion: sql::#exclusion
        }
    }
}

pub(super) fn emit_model_data(
    files: &mut BTreeMap<String, Vec<u8>>,
    compiled: &super::operations::ModelDescription<'_>,
    default_sort: &SortKey,
) -> Result<(), GenerateError> {
    let model_name = compiled.name;
    let table = &compiled.shape;
    let api = &compiled.api;
    let model_type = rust_type_identifier(model_name.as_str());
    let row = rust_ident(&[&model_type, "Row"].concat());
    let include = format!("../wamn/{model_name}.rs");
    let connection = api
        .accessors
        .iter()
        .any(|accessor| !accessor.operation.changes_records())
        .then(|| {
            quote!(
                use wamn_guest::postgres_statements::Connection;
            )
        });
    let rows = api.operation_rows.iter().map(|row| rust_ident(&row.name));
    let permissions = compiled.operations.iter().map(|(action, facts)| {
        let name = permission_constant(*action);
        let value = facts.validated.declaration.permission.as_str();
        quote!(const #name: &str = #value;)
    });
    let mut uses_scalar = false;
    let handlers = compiled
        .operations
        .iter()
        .map(|(action, facts)| {
            let operation = facts.validated.declaration;
            match action {
                CrudAction::Get => Ok(emit_get(model_name, &row, table)),
                CrudAction::Query => {
                    let (handler, needs_scalar) = emit_query(
                        model_name,
                        &model_type,
                        table,
                        operation,
                        default_sort,
                        compiled.changes,
                    )?;
                    uses_scalar = needs_scalar;
                    Ok(handler)
                }
                CrudAction::Create => {
                    emit_create(model_name, &row, table, operation, api, compiled.number)
                }
                CrudAction::Update => emit_update(
                    model_name,
                    &row,
                    table,
                    operation,
                    facts.validated.revision()?,
                ),
                CrudAction::Delete => Ok(emit_delete(
                    model_name,
                    &model_type,
                    table,
                    facts.validated.revision()?,
                )),
            }
        })
        .collect::<Result<Vec<_>, GenerateError>>()?;
    let query = compiled
        .operations
        .contains_key(&CrudAction::Query)
        .then(|| {
            let scalar = uses_scalar.then(|| {
                quote!(
                    use wamn_guest::data_access::scalar;
                )
            });
            let changes = compiled.changes.then(|| {
                quote!(
                    use wamn_guest::data_access::changes;
                )
            });
            quote! {
                use wamn_guest::data_access::{Direction, Invalid, Page, cursor};
                #scalar
                #changes
            }
        });
    let source = quote! {
        #query
        #connection
        use super::error::{Constraints, Error};
        /// The statement accessors of the model.
        pub mod sql { include!(#include); }
        pub use sql::#row;
        #(pub use sql::#rows;)*
        #(#permissions)*
        #(#handlers)*
    };
    insert_rust(
        files,
        &format!("generated/data/{model_name}.rs"),
        HEADER,
        source,
    )
}

fn statement_error(action: CrudAction, constraints: &TokenStream) -> TokenStream {
    let permission = permission_constant(action);
    quote!(|error| Error::from_statement(&error, &#constraints, #permission))
}

/// Text and integer keys reach the data layer in their request types.
fn key_request(
    table: &super::operations::ModelShape<'_>,
) -> (TokenStream, TokenStream, TokenStream, TokenStream) {
    // Statement accessors take ownership. Keep the key for a missing row.
    match table.key {
        KeyType::Uuid => (
            quote!(&str),
            quote!(let id = wamn_guest::data_access::scalar::uuid(id).map_err(|_| Error::invalid("id"))?;),
            quote!(id.clone()),
            quote!(Error::not_found(id.0)),
        ),
        KeyType::Text => (
            request_type(SqlValueType::Text),
            TokenStream::new(),
            quote!(id.clone()),
            quote!(Error::not_found(id)),
        ),
        key @ (KeyType::Int32 | KeyType::Int64) => (
            request_type(key.column_type()),
            TokenStream::new(),
            quote!(id),
            quote!(Error::not_found(id.to_string())),
        ),
    }
}

type SourceName = wamn_package::manifest::source_name::SourceName;

fn emit_get(
    model: &SourceName,
    row: &Ident,
    table: &super::operations::ModelShape<'_>,
) -> TokenStream {
    let (id_type, parse_id, id, not_found) = key_request(table);
    let refuse = statement_error(CrudAction::Get, &quote!(Constraints::NONE));
    let doc = format!(" `{model}.get`: load one row by id.");
    quote! {
        #[doc = #doc]
        ///
        /// # Errors
        ///
        /// [`Error`] carrying the literal the operation contract declares.
        pub async fn get(connection: &mut Connection, id: #id_type) -> Result<#row, Error> {
            #parse_id
            sql::get(connection, #id).await.map_err(#refuse)?.ok_or_else(|| #not_found)
        }
    }
}

fn emit_create(
    model: &SourceName,
    row: &Ident,
    table: &super::operations::ModelShape<'_>,
    operation: &OperationDeclaration,
    api: &WamnApi,
    number: Option<(&str, &wamn_number_pattern::Pattern)>,
) -> Result<TokenStream, GenerateError> {
    let accessor = api
        .accessors
        .iter()
        .find(|accessor| accessor.operation == CrudAction::Create)
        .expect("a create has its accessor");
    let client_id = !table.generated_id;
    let id_parameter = client_id.then(|| quote!(id: &str,));
    let id_argument = client_id.then(|| quote!(id,));
    let parse_id = client_id.then(|| {
        quote!(let id = wamn_guest::data_access::scalar::uuid(id).map_err(|_| Error::invalid("id"))?;)
    });
    let parameters = operation
        .writable_fields
        .iter()
        .map(|field| {
            let column = table.column(field)?;
            let name = rust_ident(field);
            let ty = request_type(column.column_type());
            Ok(quote!(#name: Option<#ty>))
        })
        .collect::<Result<Vec<_>, GenerateError>>()?;
    let values = operation
        .writable_fields
        .iter()
        .zip(accessor.binds.iter().skip(usize::from(client_id)))
        .map(|(field, bind)| emit_value(&rust_ident(field), field, bind));
    let mut arguments = operation
        .writable_fields
        .iter()
        .map(|field| rust_ident(field))
        .collect::<Vec<_>>();
    let refuse = statement_error(CrudAction::Create, &constraints(CrudAction::Create));
    let number_keys = if let Some((field, pattern)) = number {
        let keys = pattern
            .fields()
            .into_iter()
            .map(|name| {
                let column = table.column(name)?;
                let value = key_text(column.column_type(), &rust_ident(name), column.nullable());
                Ok(quote!((#name, #value)))
            })
            .collect::<Result<Vec<_>, GenerateError>>()?;
        let target = rust_ident(field);
        let call = quote! {
            let #target = wamn_guest::postgres_statements::number_keys(&[#(#keys),*])
                .map_err(#refuse)?;
        };
        arguments.push(target);
        Some(call)
    } else {
        None
    };
    let doc = format!(" `{model}.create`: create one row in the transaction the host began");
    let arity = super::rust::argument_count_lint(
        1 + usize::from(client_id) + parameters.len(),
        "the parameters are the transaction, any supplied key, and writable fields",
    );
    Ok(quote! {
        #[doc = #doc]
        /// for the operation.
        ///
        /// # Errors
        ///
        /// [`Error`] carrying the literal the operation contract declares.
        #arity
        pub async fn create(transaction: &mut wamn_guest::postgres_statements::Transaction, #id_parameter #(#parameters),*) -> Result<#row, Error> {
            #parse_id
            #(#values)*
            #number_keys
            sql::create(transaction, #id_argument #(#arguments),*).await.map_err(#refuse)
        }
    })
}

fn key_text(ty: SqlValueType, value: &Ident, nullable: bool) -> TokenStream {
    let text = |value: TokenStream| match ty {
        SqlValueType::Text => quote!(#value.clone()),
        SqlValueType::Uuid
        | SqlValueType::Numeric
        | SqlValueType::Timestamptz
        | SqlValueType::Json => {
            quote!(#value.0.clone())
        }
        SqlValueType::Boolean
        | SqlValueType::Int32
        | SqlValueType::Int64
        | SqlValueType::Float64 => {
            quote!(#value.to_string())
        }
        SqlValueType::Bytes => unreachable!("validation refuses a bytes field in a pattern"),
    };
    if nullable {
        let text = text(quote!(value));
        quote!(#value.as_ref().map(|value| #text))
    } else {
        let text = text(quote!(#value));
        quote!(Some(#text))
    }
}

fn emit_value(name: &Ident, path: &str, bind: &AccessorBind) -> TokenStream {
    let parsed = parse(bind.statement_type, &quote!(value), path);
    if bind.nullable {
        parsed.map_or_default(|parsed| {
            quote! {
                let #name = match #name { Some(value) => Some(#parsed?), None => None };
            }
        })
    } else {
        let parsed = parsed.map_or_else(|| quote!(value), |parsed| quote!(#parsed?));
        quote! {
            let Some(value) = #name else { return Err(Error::invalid(#path)); };
            let #name = #parsed;
        }
    }
}

fn emit_update(
    model: &SourceName,
    row: &Ident,
    table: &super::operations::ModelShape<'_>,
    operation: &OperationDeclaration,
    revision: &super::Column,
) -> Result<TokenStream, GenerateError> {
    let (id_type, parse_id, id, not_found) = key_request(table);
    let mut parameters = TokenStream::new();
    let mut body = TokenStream::new();
    let mut arguments = TokenStream::new();
    for field in &operation.writable_fields {
        let column = table.column(field)?;
        let name = rust_ident(field);
        let path = ["change.", field].concat();
        let present = rust_ident(&[field, "_present"].concat());
        let ty = request_type(column.column_type());
        parameters.extend(quote!(, #name: Option<Option<#ty>>));
        if !column.nullable() {
            body.extend(
                quote!(if matches!(#name, Some(None)) { return Err(Error::invalid(#path)); }),
            );
        }
        let parsed = parse(column.column_type(), &quote!(value), &path);
        let value = parsed.map_or_else(
            || quote!(#name.flatten()),
            |parsed| quote!(match #name.flatten() { Some(value) => Some(#parsed?), None => None }),
        );
        body.extend(quote! {
            let #present = #name.is_some();
            let #name = #value;
        });
        arguments.extend(quote!(, #present, #name));
    }
    let members = table.columns().iter().map(|column| {
        let name = rust_ident(column.name());
        if column.nullable() {
            quote!(#name: row.#name)
        } else {
            quote!(#name: row.#name.ok_or_else(Error::internal)?)
        }
    });
    let refuse = statement_error(CrudAction::Update, &constraints(CrudAction::Update));
    let doc = format!(" `{model}.update`: change one row at the revision the caller last read.");
    let success = quote!(Ok(#row { #(#members),* }));
    let (revision_rust, expected, outcome) =
        revision_outcome(revision, sql::OUTCOME_UPDATED, &success, &not_found);
    let arity = super::rust::argument_count_lint(
        3 + operation.writable_fields.len(),
        "the parameters are the transaction, key, revision, and writable fields",
    );
    Ok(quote! {
        #[doc = #doc]
        ///
        /// # Errors
        ///
        /// [`Error`] carrying the literal the operation contract declares.
        #arity
        pub async fn update(transaction: &mut wamn_guest::postgres_statements::Transaction, id: #id_type, #expected: #revision_rust #parameters) -> Result<#row, Error> {
            #parse_id
            #body
            let row = sql::update(transaction, #id, #expected #arguments).await.map_err(#refuse)?;
            #outcome
        }
    })
}

fn emit_delete(
    model: &SourceName,
    model_type: &str,
    table: &super::operations::ModelShape<'_>,
    revision: &super::Column,
) -> TokenStream {
    let (id_type, parse_id, id, not_found) = key_request(table);
    let refuse = statement_error(CrudAction::Delete, &constraints(CrudAction::Delete));
    let doc = format!(" `{model}.delete`: delete one row at the revision the caller last read.");
    let row = rust_ident(&[model_type, "DeleteRow"].concat());
    let (revision_rust, expected, outcome) =
        revision_outcome(revision, sql::OUTCOME_DELETED, &quote!(Ok(row)), &not_found);
    quote! {
        #[doc = #doc]
        ///
        /// # Errors
        ///
        /// [`Error`] carrying the literal the operation contract declares.
        pub async fn delete(transaction: &mut wamn_guest::postgres_statements::Transaction, id: #id_type, #expected: #revision_rust) -> Result<#row, Error> {
            #parse_id
            let row = sql::delete(transaction, #id, #expected).await.map_err(#refuse)?;
            #outcome
        }
    }
}

fn revision_outcome(
    revision: &super::Column,
    success_literal: &str,
    success: &TokenStream,
    not_found: &TokenStream,
) -> (TokenStream, Ident, TokenStream) {
    let ty = revision.column_type();
    let revision_rust = request_type(ty);
    let expected = rust_ident(&["expected_", revision.name()].concat());
    let observed = rust_ident(&["observed_", revision.name()].concat());
    let expected_value = widen(ty, quote!(#expected));
    let observed_value = widen(ty, quote!(row.#observed.ok_or_else(Error::internal)?));
    let not_found_outcome = sql::OUTCOME_NOT_FOUND;
    let conflict = sql::OUTCOME_CONCURRENCY_CONFLICT;
    let outcome = quote! {
        match row.outcome.as_deref() {
            Some(#success_literal) => #success,
            Some(#not_found_outcome) => Err(#not_found),
            Some(#conflict) => Err(Error::conflict(#expected_value, #observed_value)),
            _ => Err(Error::internal()),
        }
    };
    (revision_rust, expected, outcome)
}

fn direction_tokens(direction: wamn_package::manifest::CursorDirection) -> TokenStream {
    match direction {
        wamn_package::manifest::CursorDirection::Ascending => quote!(Direction::Ascending),
        wamn_package::manifest::CursorDirection::Descending => quote!(Direction::Descending),
    }
}

fn emit_query(
    model: &SourceName,
    model_type: &str,
    table: &super::operations::ModelShape<'_>,
    operation: &OperationDeclaration,
    default_sort: &SortKey,
    changes: bool,
) -> Result<(TokenStream, bool), GenerateError> {
    let row_name = if changes {
        changes_record_name(model_type)
    } else {
        format!("{model_type}Row")
    };
    let row = rust_ident(&row_name);
    let tie_breaker = rust_ident(crate::key::ID_FIELD);
    let id_type = cursor_key_type(table.key.column_type());

    let mut members = Vec::new();
    let mut binds = TokenStream::new();
    let mut arguments = TokenStream::new();
    let mut derive_eq = true;
    let mut uses_scalar = false;
    for filter in &operation.filters {
        let name = rust_ident(&filter.field);
        let parameter = rust_ident(&[&filter.field, "_filter"].concat());
        let (member, bind, needs_scalar) = match filter.match_mode {
            FilterMatch::Exact => {
                let ty = table.column(&filter.field)?.column_type();
                let member = request_type(ty);
                derive_eq &= ty != SqlValueType::Float64;
                // The SQL predicate casts each JSON array element from text.
                let encode = match ty {
                    SqlValueType::Boolean | SqlValueType::Int32 | SqlValueType::Int64 => {
                        Some(quote! {
                            write!(encoded, "{value}").expect("write to a string");
                        })
                    }
                    SqlValueType::Float64 => Some(quote! {
                        if value.is_finite() {
                            write!(encoded, "{value}").expect("write to a string");
                        } else if value.is_nan() {
                            encoded.push_str("NaN");
                        } else if value.is_sign_negative() {
                            encoded.push_str("-Infinity");
                        } else {
                            encoded.push_str("Infinity");
                        }
                    }),
                    SqlValueType::Bytes => Some(quote! {
                        encoded.push_str(r"\\x");
                        for byte in value {
                            write!(encoded, "{byte:02x}").expect("write to a string");
                        }
                    }),
                    SqlValueType::Text
                    | SqlValueType::Numeric
                    | SqlValueType::Timestamptz
                    | SqlValueType::Uuid => None,
                    SqlValueType::Json => unreachable!("validation refuses exact JSON filters"),
                };
                let needs_scalar = encode.is_none();
                let bind = encode.map_or_else(
                    || quote!(input.#name.as_deref().map(scalar::json_list)),
                    |encode| {
                        quote!(input.#name.as_deref().map(|values| {
                            use std::fmt::Write as _;
                            let mut encoded = String::from("[");
                            for (index, value) in values.iter().enumerate() {
                                if index != 0 {
                                    encoded.push(',');
                                }
                                encoded.push('"');
                                #encode
                                encoded.push('"');
                            }
                            encoded.push(']');
                            wamn_guest::postgres_statements::Json(encoded)
                        }))
                    },
                );
                (quote!(Option<Vec<#member>>), bind, needs_scalar)
            }
            FilterMatch::Contains | FilterMatch::Prefix => (
                quote!(Option<Vec<String>>),
                quote!(input.#name.as_deref().map(scalar::json_list)),
                true,
            ),
            FilterMatch::IsNull => (
                quote!(Option<bool>),
                quote!(input.#name.map(scalar::json_boolean)),
                true,
            ),
            FilterMatch::Range => (
                quote!(Option<wamn_guest::data_access::Range>),
                quote!(input.#name.as_ref().map(|range| scalar::json_range(range.min.as_deref(), range.max.as_deref()))),
                true,
            ),
        };
        uses_scalar |= needs_scalar;
        members.push((name, member));
        binds.extend(quote!(let #parameter = #bind;));
        arguments.extend(quote!(#parameter,));
    }
    if operation.search.is_some() {
        members.push((rust_ident("search"), quote!(Option<String>)));
        binds.extend(quote!(let search = input.search;));
        arguments.extend(quote!(search,));
    }
    members.extend([
        (rust_ident("sort_field"), quote!(Option<String>)),
        (rust_ident("sort_direction"), quote!(Option<String>)),
        (rust_ident("cursor"), quote!(Option<String>)),
        (rust_ident("limit"), quote!(i64)),
    ]);
    super::unique_fields(model, members.iter().map(|(name, _)| name))?;
    let members = members
        .into_iter()
        .map(|(name, ty)| quote!(pub #name: #ty,));
    let changes_split = changes.then(|| {
        let live_row = model_live_row(table, &row);
        quote!(let (changes_cursor, rows) = changes::page::<_, _, #id_type>(MODEL, rows, |row| row.changes_cursor, #live_row)?;)
    });
    let changes_wrap =
        changes.then(|| quote!(.map(|page| page.with_changes_cursor(changes_cursor))));
    let variants = query_variants(operation, default_sort).into_iter().map(|(field, direction)| {
        let direction_name = sql::direction_name(direction);
        let direction = direction_tokens(direction);
        let function = rust_ident(&["query_", field, "_", direction_name].concat());
        let key_column = table.column(field)?;
        let key_type = cursor_key_type(key_column.column_type());
        let key_member = rust_ident(if changes && field == "row_version" { "model_row_version" } else { field });
        let encode = if key_column.nullable() {
            quote!(row.#key_member.as_ref().ok_or(Invalid).and_then(|key| cursor::id::encode_with_id(#field, #direction, key, &row.#tie_breaker)))
        } else {
            quote!(cursor::id::encode_with_id(#field, #direction, &row.#key_member, &row.#tie_breaker))
        };
        Ok(quote! {
            (#field, #direction) => {
                let (cursor_key, cursor_id) = match input.cursor.as_deref() {
                    Some(encoded) => {
                        let (key, id) = cursor::id::decode_with_id::<#key_type, #id_type>(encoded, #field, #direction)
                            .map_err(|Invalid| Error::invalid("cursor"))?;
                        (Some(key), Some(id))
                    }
                    None => (None, None),
                };
                let rows = sql::#function(connection, #arguments cursor_key, cursor_id, input.limit + 1)
                    .await.map_err(|error| query_statement(&error))?;
                #changes_split
                Page::new(rows, input.limit, |row| { #encode.map_err(|Invalid| Error::internal()) }) #changes_wrap
            }
        })
    }).collect::<Result<Vec<_>, GenerateError>>()?;
    let default_field = &default_sort.field;
    let default_direction = direction_tokens(default_sort.direction);
    let range = operation
        .filters
        .iter()
        .any(|filter| matches!(filter.match_mode, FilterMatch::Range))
        .then(|| {
            quote!(
                pub use wamn_guest::data_access::Range;
            )
        });
    let input_doc = format!(" The `{model}.query` request, after its operation filled the limit.");
    let query_doc = format!(" `{model}.query`: one keyset page in the requested sort.");
    let permission = permission_constant(CrudAction::Query);
    let changes = changes.then(|| emit_changes(model, &row, table, &binds, &arguments));
    let eq = derive_eq.then(|| quote!(Eq,));
    let handler = quote! {
        #range
        #[doc = #input_doc]
        #[derive(Clone, Debug, Default, #eq PartialEq)]
        pub struct QueryInput {
            #(#members)*
        }
        fn query_statement(error: &wamn_guest::postgres_statements::StatementError) -> Error {
            Error::from_statement(error, &Constraints::NONE, #permission)
        }
        #[doc = #query_doc]
        ///
        /// The contract's order holds: the sort and the cursor first, then the
        /// statement. The operation validated the limit.
        ///
        /// # Errors
        ///
        /// [`Error`] carrying the literal the operation contract declares.
        pub async fn query(connection: &mut Connection, input: QueryInput) -> Result<Page<#row>, Error> {
            let sort = match (input.sort_field.as_deref(), input.sort_direction.as_deref()) {
                (None, None) => (#default_field, #default_direction),
                (Some(field), Some("ascending")) => (field, Direction::Ascending),
                (Some(field), Some("descending")) => (field, Direction::Descending),
                _ => return Err(Error::invalid("sort")),
            };
            #binds
            match sort {
                #(#variants)*
                _ => Err(Error::invalid("sort")),
            }
        }
        #changes
    };
    Ok((handler, uses_scalar))
}

/// Emit the page helper and the changes read.
fn emit_changes(
    model: &SourceName,
    row: &Ident,
    table: &super::operations::ModelShape<'_>,
    binds: &TokenStream,
    arguments: &TokenStream,
) -> TokenStream {
    let id_type = cursor_key_type(table.key.column_type());
    let live_row = model_live_row(table, row);
    let columns = change_columns();
    let input = if binds.is_empty() {
        quote!(_input)
    } else {
        quote!(input)
    };
    let model_name = model.as_str();
    let input_doc = format!(" The changes part of a `{model}.query` request, after its operation");
    let changes_doc =
        format!(" `{model}.query` with the changes part: the rows that changed in the");
    quote! {
        /// The model name a changes cursor carries.
        const MODEL: &str = #model_name;
        #[doc = #input_doc]
        /// filled the limit.
        #[derive(Clone, Debug, Default, Eq, PartialEq)]
        pub struct ChangesInput {
            pub cursor: Option<String>,
            pub limit: i64,
        }
        #[doc = #changes_doc]
        /// target of the list's filters since the cursor, one entry per row.
        ///
        /// A row that left the target, or was deleted, is a change with no data.
        ///
        /// # Errors
        ///
        /// [`Error`] carrying the literal the operation contract declares.
        pub async fn changes(connection: &mut Connection, #input: QueryInput, part: ChangesInput) -> Result<changes::id::Changes<#row, #id_type>, Error> {
            let (cursor_transaction, cursor_id) = changes::position::<#id_type>(MODEL, part.cursor.as_deref())?;
            #binds
            let rows = sql::changes(connection, #arguments cursor_transaction, cursor_id, part.limit + 1)
                .await.map_err(|error| query_statement(&error))?;
            changes::changes(MODEL, part.cursor.as_deref(), part.limit, rows, #columns, #live_row)
        }
    }
}

fn model_live_row(table: &super::operations::ModelShape<'_>, row_type: &Ident) -> TokenStream {
    let members = table
        .columns()
        .iter()
        .filter(|column| column.name() != "id")
        .map(|column| {
            let name = rust_ident(column.name());
            let member = if column.name() == "row_version" {
                rust_ident("model_row_version")
            } else {
                name.clone()
            };
            if column.nullable() {
                quote!(#member: row.#name,)
            } else {
                quote!(#member: row.#name.ok_or_else(Error::internal)?,)
            }
        });
    quote!(|row, row_version| {
        let Some(id) = row.id else { return Ok(None); };
        Ok(Some(#row_type { id, row_version, #(#members)* }))
    })
}

pub(super) fn change_columns() -> TokenStream {
    quote!(|row| changes::ChangeColumns {
        end: row.changes_end,
        expired: row.expired,
        id: row.change_id.take(),
        transaction: row.change_transaction,
        present: row.present,
    })
}

/// Emit the data index and the package's sequences.
pub(super) fn emit_package_data(
    files: &mut BTreeMap<String, Vec<u8>>,
    manifest: &PackageManifest,
    patterns: &BTreeMap<&SourceName, wamn_number_pattern::Pattern>,
) -> Result<(), GenerateError> {
    let modules = package_modules(manifest, "operations", "changes");
    if modules.is_empty() && manifest.sequences.is_empty() {
        return Ok(());
    }
    let sequences = if manifest.sequences.is_empty() {
        None
    } else {
        insert_rust(
            files,
            "generated/data/sequences.rs",
            HEADER,
            emit_sequences(manifest, patterns)?,
        )?;
        Some(quote! {
            /// The package's sequences.
            pub mod sequences { include!("sequences.rs"); }
        })
    };
    insert_rust(
        files,
        "generated/data/mod.rs",
        HEADER,
        quote! {
            pub use wamn_guest::data_access::error;
            #modules
            #sequences
        },
    )
}

pub(super) fn package_modules(
    manifest: &PackageManifest,
    model_description: &str,
    changes_description: &str,
) -> TokenStream {
    let module = |stem: &str, doc: String| {
        let path = format!("{stem}.rs");
        let name = rust_ident(stem);
        quote!(#[doc = #doc] pub mod #name { include!(#path); })
    };
    let models = manifest
        .models
        .iter()
        .filter(|(_, model)| !model.operations.is_empty())
        .map(|(name, _)| {
            module(
                name.as_str(),
                format!(" The generated `{name}` {model_description}."),
            )
        });
    let authored_reads = manifest
        .custom_operations
        .iter()
        .filter(|(_, operation)| operation.changes == Some(true))
        .map(|(name, _)| {
            module(
                &wamn_package::manifest::custom_artifact_stem(name),
                format!(" The authored `{name}` {changes_description}."),
            )
        });
    quote!(#(#models)* #(#authored_reads)*)
}

fn emit_sequences(
    manifest: &PackageManifest,
    patterns: &BTreeMap<&SourceName, wamn_number_pattern::Pattern>,
) -> Result<TokenStream, GenerateError> {
    let mut modules = TokenStream::new();
    for (name, sequence) in &manifest.sequences {
        let name_text = name.as_str();
        let module = rust_ident(name_text);
        let pattern = patterns.get(name).ok_or_else(|| {
            GenerateError::new(
                ManifestErrorType::InvalidManifest,
                format!("sequence {name} has no parsed pattern"),
            )
        })?;
        let field_names = pattern.fields();
        let fields = field_names
            .iter()
            .map(|name| rust_ident(name))
            .collect::<Vec<_>>();
        let keys = field_names
            .iter()
            .zip(&fields)
            .map(|(name, field)| quote!((#name, Some(#field))));
        let (key_type, parameter, bind) = if fields.is_empty() {
            (None, None, None)
        } else {
            let key = rust_ident(&[&rust_type_identifier(name_text), "Key"].concat());
            (
                Some(quote! {
                    /// The values the pattern names, as text.
                    #[derive(Clone, Debug, Default, Eq, PartialEq)]
                    pub struct #key { #(pub #fields: String,)* }
                }),
                Some(quote!(key: #key)),
                Some(quote!(let #key { #(#fields),* } = key;)),
            )
        };
        let keys = quote!(#(#keys),*);
        let doc = format!(
            " The `{name}` sequence, pattern `{}` by default.",
            sequence.pattern.escape_debug()
        );
        modules.extend(quote! {
            #[doc = #doc]
            pub mod #module {
                #key_type
                /// The next number, which advances the counter in the operation
                /// transaction: consumed on commit, never on rollback.
                ///
                /// # Errors
                ///
                /// The host's refusal.
                pub async fn next(#parameter) -> Result<String, wamn_guest::postgres_statements::StatementError> {
                    #bind
                    let mut transaction = wamn_guest::postgres_statements::operation_transaction().await?;
                    wamn_guest::postgres_statements::next_number(&mut transaction, #name_text, &[#keys]).await
                }
                /// The current number, the last one issued for the key, with no
                /// lock and no advance. Never for assignment.
                ///
                /// # Errors
                ///
                /// The host's refusal, and SQLSTATE `P0002` when no number was
                /// issued yet.
                pub async fn peek(#parameter) -> Result<String, wamn_guest::postgres_statements::StatementError> {
                    #bind
                    let mut transaction = wamn_guest::postgres_statements::operation_transaction().await?;
                    wamn_guest::postgres_statements::peek_number(&mut transaction, #name_text, &[#keys]).await
                }
            }
        });
    }
    Ok(modules)
}
