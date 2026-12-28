//! Inline publication schemas and OpenAPI from compiled operations.
use super::client_fields::{FieldIr, FieldType, fields_of};
use super::operations::CompiledOperation;
use super::{OperationDescription, PAGE_LIMIT, insert_json_line};
use crate::openapi::{add_route, document, scalar};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use wamn_component_policy::PackageManifest;
use wamn_package::canonical_name::CanonicalName;
use wamn_package::local_operation::LocalOperation;
use wamn_package::manifest::ManifestError as GenerateError;
use wamn_package::manifest::deploy::CompiledComponentDeclaration;
use wamn_package::manifest::source_name::SourceName;
use wamn_package::manifest::{
    ContractFieldDeclaration, ENVELOPE, ManifestErrorType, OperationVisibility, RAW_BODY_MAXIMUM,
    ResultClass, RoutesDeclaration,
};
use wamn_package::registered_operation::RegisteredOperation;
use wamn_package::{
    AttachmentAuthPolicy, ComponentOperationDeclaration, ComponentPortDeclaration, PackageName,
};
use wamn_scalar::SqlValueType;

pub const ATTACHMENTS: &str = "generated/publication/attachments.json";
pub const COMPONENTS: &str = "generated/publication/components.json";

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct HttpAttachment<'a> {
    package_id: &'a PackageName,
    component: &'a SourceName,
    operation: &'a RegisteredOperation,
    registered_operation: &'a RegisteredOperation,
    definition_hash: wamn_digest::Digest,
    definition: HttpDefinition<'a>,
    auth_policy: &'a Value,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct HttpDefinition<'a> {
    id: CanonicalName,
    #[serde(rename = "type")]
    type_: &'static str,
    route: HttpPath,
    input_schema: &'a Value,
    raw_body_bytes: RawBodyBytes,
}

#[derive(Serialize)]
struct HttpPath {
    path: String,
}

struct ValidatedRoute<'a> {
    component: &'a SourceName,
    description: &'a OperationDescription,
    path: HttpPath,
}

#[derive(Serialize)]
struct RawBodyBytes {
    maximum: u32,
}

pub(super) fn emit_package_publication(
    files: &mut BTreeMap<String, Vec<u8>>,
    manifest: &PackageManifest,
    operations: &BTreeMap<LocalOperation, CompiledOperation>,
) -> Result<(), GenerateError> {
    let mut components = component_declarations(manifest)?;
    let mut routes = BTreeMap::new();
    for (local, compiled) in operations {
        if compiled.description.operation.type_ == wamn_package::OperationType::ScreenTopic {
            continue;
        }
        let (module, action) = local.as_str().split_once('.').ok_or_else(|| {
            GenerateError::new(
                ManifestErrorType::InvalidOperation,
                format!("operation {local} needs a group and name"),
            )
        })?;
        let (component, is_model_operation) = operation_component(manifest, local, module, action)?;
        let declaration = components.get_mut(component).ok_or_else(|| {
            GenerateError::new(
                ManifestErrorType::InvalidComponent,
                format!("operation {local} references unknown component {component}"),
            )
        })?;
        publish_component_operation(declaration, manifest, local, component, compiled)?;
        if let Some((id, path)) = validate_route(
            &manifest.routes,
            local,
            (module, action),
            is_model_operation,
        )? {
            match routes.entry(id) {
                Entry::Vacant(entry) => {
                    entry.insert(ValidatedRoute {
                        component,
                        description: &compiled.description,
                        path,
                    });
                }
                Entry::Occupied(entry) => {
                    return Err(GenerateError::new(
                        ManifestErrorType::InvalidManifest,
                        format!("duplicate HTTP attachment id {}", entry.key()),
                    ));
                }
            }
        }
    }
    let auth_policy =
        AttachmentAuthPolicy::from(manifest.routes.auth_modes.unwrap_or_default()).to_value();
    let attachments = route_attachments(routes, &components, &manifest.package.id, &auth_policy);
    insert_json_line(files, ATTACHMENTS, &attachments)?;
    insert_json_line(files, COMPONENTS, &components)?;
    insert_json_line(
        files,
        "generated/openapi.json",
        &openapi(manifest, operations, &attachments, &components),
    )
}

fn component_declarations(
    manifest: &PackageManifest,
) -> Result<BTreeMap<&SourceName, CompiledComponentDeclaration>, GenerateError> {
    let mut components = BTreeMap::new();
    let interface_version: CanonicalName = "0.1.0".parse().expect("fixed interface version");
    for (component, declaration) in &manifest.components {
        for (export, operation) in &declaration.exports {
            if operation.registered_operation.is_some() {
                return Err(wamn_package::manifest::ManifestError::new(
                    wamn_package::manifest::ManifestErrorType::InvalidManifest,
                    format!("component export {export} cannot declare a registered operation"),
                ));
            }
        }
        components.insert(
            component,
            CompiledComponentDeclaration {
                interface_version: interface_version.clone(),
                operations: declaration.exports.clone(),
                edge_connections: declaration.edge_connections,
                connections: manifest.component_connections(component)?,
            },
        );
    }
    Ok(components)
}

fn operation_component<'a>(
    manifest: &'a PackageManifest,
    local: &LocalOperation,
    module: &str,
    action: &str,
) -> Result<(&'a SourceName, bool), GenerateError> {
    let model_operation = manifest.models.get(module).and_then(|model| {
        model
            .operations
            .iter()
            .find(|(operation, _)| operation.as_str() == action)
            .map(|(_, declaration)| declaration)
    });
    let component = model_operation
        .and_then(|operation| operation.component.as_ref())
        .or_else(|| {
            manifest
                .custom_operations
                .get(local)
                .and_then(|operation| operation.component.as_ref())
        })
        .or_else(|| {
            (manifest.components.len() == 1)
                .then(|| manifest.components.keys().next())
                .flatten()
        })
        .ok_or_else(|| {
            GenerateError::new(
                ManifestErrorType::InvalidComponent,
                format!("operation {local} needs a component"),
            )
        })?;
    Ok((component, model_operation.is_some()))
}

fn validate_route(
    routes: &RoutesDeclaration,
    local: &LocalOperation,
    (module, action): (&str, &str),
    is_model_operation: bool,
) -> Result<Option<(CanonicalName, HttpPath)>, GenerateError> {
    let exposure = routes.operations.get(local);
    if !is_model_operation && exposure.is_none() {
        return Ok(None);
    }
    let id =
        wamn_routes::route_attachment_id(routes.id_prefix.as_deref().unwrap_or(""), module, action);
    let id = exposure.map_or(id, |exposure| exposure.id.clone());
    let path = exposure.map_or_else(
        || wamn_routes::route_path(routes.path_prefix.as_deref().unwrap_or(""), module, action),
        |exposure| exposure.path.clone(),
    );
    let path = wamn_routes::exposure::normalize_http_route(
        &wamn_routes::exposure::HttpRoute {
            path,
            method: "POST".to_owned(),
        },
        id.as_str(),
    )
    .map_err(|source| GenerateError::new(ManifestErrorType::InvalidManifest, source.to_string()))?
    .path;
    Ok(Some((id, HttpPath { path })))
}

fn route_attachments<'a>(
    routes: BTreeMap<CanonicalName, ValidatedRoute<'a>>,
    components: &'a BTreeMap<&SourceName, CompiledComponentDeclaration>,
    package_id: &'a PackageName,
    auth_policy: &'a Value,
) -> BTreeMap<CanonicalName, HttpAttachment<'a>> {
    routes
        .into_iter()
        .map(|(id, route)| {
            let identity = &route.description.operation.operation;
            let input_schema = &components[route.component].operations[identity.as_str()]
                .input_ports
                .iter()
                .find(|port| port.name == "input")
                .expect("published operation has an input port")
                .schema;
            let definition = HttpDefinition {
                id: id.clone(),
                type_: "http",
                route: route.path,
                input_schema,
                raw_body_bytes: RawBodyBytes {
                    maximum: route
                        .description
                        .input
                        .raw_body_bytes
                        .as_ref()
                        .map_or(RAW_BODY_MAXIMUM, |bound| bound.maximum),
                },
            };
            let definition_hash = wamn_digest::canonical_json_sha256(
                &serde_json::to_value(&definition).expect("route definition serializes"),
            );
            (
                id,
                HttpAttachment {
                    package_id,
                    component: route.component,
                    operation: identity,
                    registered_operation: identity,
                    definition_hash,
                    definition,
                    auth_policy,
                },
            )
        })
        .collect()
}

fn publish_component_operation(
    declaration: &mut CompiledComponentDeclaration,
    manifest: &PackageManifest,
    local: &LocalOperation,
    component: &SourceName,
    compiled: &CompiledOperation,
) -> Result<(), GenerateError> {
    let description = &compiled.description;
    let identity = &description.operation.operation;
    let input = input_schema(compiled);
    let result = result_schema(compiled);
    let registered = description.operation.visibility == OperationVisibility::Public;
    let published = ComponentOperationDeclaration {
        registered_operation: registered.then(|| identity.clone()),
        committed_result_schema: (registered
            && !description.operation.type_.is_read()
            && description.result.is_some())
        .then(|| json!({"type": "array", "items": result["items"]["oneOf"][0]})),
        input_ports: vec![ComponentPortDeclaration {
            name: "input".parse().expect("fixed input port"),
            schema: input,
        }],
        output_ports: description
            .result
            .as_ref()
            .map(|_| ComponentPortDeclaration {
                name: "main".parse().expect("fixed output port"),
                schema: result,
            })
            .into_iter()
            .collect(),
        parameters: manifest.components[component]
            .parameters
            .get(local.as_str())
            .cloned()
            .unwrap_or_default(),
    };
    let export = CanonicalName::from(identity.clone());
    if declaration.operations.insert(export, published).is_some() {
        return Err(GenerateError::new(
            ManifestErrorType::InvalidManifest,
            format!("component export {identity} is already generated"),
        ));
    }
    Ok(())
}

fn input_schema(compiled: &CompiledOperation) -> Value {
    let description = &compiled.description;
    if description.input.writable_fields.is_some() {
        return super::routes::route_input_schema(&description.input, &compiled.input_fields);
    }
    let mut object = object_schema(&compiled.input_fields, false);
    if description.operation.lists.is_some() && description.result.is_some() {
        let (path, pointer) = if compiled.request_wrapped {
            ("value.limit", "/properties/value/properties/limit")
        } else {
            ("limit", "/properties/limit")
        };
        if let Some(field) = description
            .input
            .fields
            .iter()
            .flatten()
            .find(|field| field.path == path)
            && let Some(schema) = page_limit_schema(field)
            && let Some(limit) = object.pointer_mut(pointer)
        {
            *limit = schema;
        }
    }
    if let Some(changes) = &description.input.changes {
        object["properties"]["changes"] = json!({"type": "object", "additionalProperties": false, "properties": {
            "cursor": {"type": "string", "minLength": 1},
            "limit": {"type": "integer", "minimum": changes.limit.minimum, "maximum": changes.limit.maximum}
        }});
    }
    if description.result.is_none() {
        return object;
    }
    let envelope = description.input.envelope.as_ref();
    json!({"type": "array", "items": object,
        "minItems": envelope.map_or(ENVELOPE.minimum, |envelope| envelope.limit.minimum),
        "maxItems": envelope.map_or(ENVELOPE.maximum, |envelope| envelope.limit.maximum)})
}

fn page_limit_schema(field: &ContractFieldDeclaration) -> Option<Value> {
    let mut schema = match field.ty {
        SqlValueType::Int32 => json!({"type": "integer"}),
        SqlValueType::Int64 => json!({
            "type": "string",
            "enum": (PAGE_LIMIT.minimum..=PAGE_LIMIT.maximum).map(|value| value.to_string()).collect::<Vec<_>>(),
        }),
        _ => return None,
    };
    schema["minimum"] = json!(PAGE_LIMIT.minimum);
    schema["maximum"] = json!(PAGE_LIMIT.maximum);
    Some(nullable_schema(schema, field.nullable))
}

fn field_schema(field: &FieldIr, all_required: bool) -> Value {
    let mut schema = match field.ty {
        FieldType::Object => object_schema(&field.children, all_required),
        FieldType::Array => {
            let mut schema = json!({"type": "array", "items": if let [item] = field.children.as_slice() && item.path == field.path { field_schema(item, all_required) } else { object_schema(&field.children, all_required) }});
            if let Some(minimum) = field.minimum {
                schema["minItems"] = json!(minimum);
            }
            if let Some(maximum) = field.maximum {
                schema["maxItems"] = json!(maximum);
            }
            schema
        }
        FieldType::Scalar(ty) => scalar(ty),
    };
    if !field.values.is_empty() {
        schema["enum"] = json!(field.values);
    }
    nullable_schema(schema, field.nullable)
}

fn nullable_schema(mut schema: Value, nullable: bool) -> Value {
    if nullable {
        if let Some(ty) = schema.get("type").cloned() {
            schema["type"] = json!([ty, "null"]);
        }
        if let Some(values) = schema.get_mut("enum").and_then(Value::as_array_mut) {
            values.push(Value::Null);
        }
    }
    schema
}

fn object_schema(fields: &[FieldIr], all_required: bool) -> Value {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for field in fields {
        let name = field
            .path
            .rsplit('.')
            .next()
            .unwrap_or(&field.path)
            .trim_end_matches("[]");
        let schema = field_schema(field, all_required);
        properties.insert(name.to_owned(), schema);
        if all_required || field.required {
            required.push(name);
        }
    }
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

fn document_fields(schema: &mut Value, fields: &[FieldIr]) {
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for (name, property) in properties {
            let field = fields.iter().find(|field| {
                field
                    .path
                    .rsplit('.')
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches("[]")
                    == name
            });
            // A repeated scalar carries its authored text on the item descriptor.
            let item = field.and_then(|field| match field.children.as_slice() {
                [item] if item.path == field.path => Some(item),
                _ => None,
            });
            let label = field
                .and_then(|field| field.label.as_deref())
                .or_else(|| item.and_then(|item| item.label.as_deref()));
            property["title"] =
                label.map_or_else(|| json!(name.replace('_', " ")), |label| json!(label));
            if let Some(description) = field
                .and_then(|field| field.description.as_deref())
                .or_else(|| item.and_then(|item| item.description.as_deref()))
            {
                property["description"] = json!(description);
            }
            document_fields(
                property,
                field.map_or(&[], |field| field.children.as_slice()),
            );
        }
    }
    if let Some(items) = schema.get_mut("items") {
        document_fields(items, fields);
    }
}

fn result_schema(compiled: &CompiledOperation) -> Value {
    let description = &compiled.description;
    let Some(result) = &description.result else {
        return Value::Null;
    };
    let row = object_schema(&fields_of(&result.fields), true);
    let mut value = match result.class {
        ResultClass::One => row.clone(),
        ResultClass::BoundedList => {
            json!({"type": "object", "properties": {"rows": {"type": "array", "items": row, "maxItems": PAGE_LIMIT.maximum}}, "required": ["rows"], "additionalProperties": false})
        }
        ResultClass::OptionalOne => json!({"anyOf": [row, {"type": "null"}]}),
        ResultClass::Page => json!({"type": "object", "properties": {
            "item": {"type": "array", "items": row, "maxItems": PAGE_LIMIT.maximum},
            "next_cursor": {"type": ["string", "null"]},
            "cursor": {"type": "string"}
        }, "required": ["item", "next_cursor"], "additionalProperties": false}),
    };
    if description.input.changes.is_some() {
        value["required"] = json!(["item", "next_cursor", "cursor"]);
        let key = description
            .operation
            .lists
            .as_ref()
            .and_then(|lists| lists.key_field.first().map(String::as_str))
            .unwrap_or("id");
        let id = row["properties"]
            .get(key)
            .cloned()
            .unwrap_or_else(|| json!({"type": "string"}));
        let changes = json!({"type": "object", "required": ["rows", "next_cursor", "complete"], "additionalProperties": false, "properties": {
            "rows": {"type": "array", "maxItems": PAGE_LIMIT.maximum, "items": {"type": "object", "required": ["id", "row_version", "deleted"], "additionalProperties": false, "properties": {
                "id": id, "row_version": {"type": "string"}, "deleted": {"type": "boolean"}, "data": row
            }}},
            "next_cursor": {"type": "string"}, "complete": {"type": "boolean"}
        }});
        value = json!({"oneOf": [value, changes]});
    }
    // Several constraints can report one refusal. Its operation has one variant,
    // so publish one alternative with the shared required detail members.
    let mut refusals = BTreeMap::<&str, (BTreeSet<&str>, serde_json::Map<String, Value>)>::new();
    for case in &description.errors.cases {
        let literal = case.literal.as_str();
        let required = case
            .detail
            .required
            .iter()
            .copied()
            .map(wamn_package::manifest::OperationErrorDetailKey::as_str)
            .collect();
        let properties = case
            .detail
            .types
            .iter()
            .map(|(&name, ty)| (name.as_str().to_owned(), scalar(*ty)))
            .collect();
        match refusals.entry(literal) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert((required, properties));
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let (shared, members) = entry.get_mut();
                shared.retain(|name| required.contains(name));
                members.extend(properties);
            }
        }
    }
    let cases = refusals.into_iter().map(|(literal, (required, properties))| {
        json!({"type": "object", "properties": {
            "code": {"const": literal},
            "detail": {"type": "object", "properties": properties, "required": required, "additionalProperties": false}
        }, "required": ["code", "detail"], "additionalProperties": false})
    }).collect::<Vec<_>>();
    let error = json!({"oneOf": cases});
    let keyed = description.input.scalar_inputs.contains_key("request_id")
        || description
            .input
            .fields
            .iter()
            .flatten()
            .any(|field| field.path == "request_id");
    let outcome = |member: &str, schema: Value| {
        let mut properties = serde_json::Map::from_iter([(member.to_owned(), schema)]);
        let mut required = vec![member];
        if keyed {
            properties.insert("request_id".to_owned(), json!({"type": "string"}));
            required.push("request_id");
        }
        json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
    };
    let item = json!({"oneOf": [outcome("value", value), outcome("error", error)]});
    json!({"type": "array", "items": item})
}

fn openapi(
    manifest: &PackageManifest,
    operations: &BTreeMap<LocalOperation, CompiledOperation>,
    attachments: &BTreeMap<CanonicalName, HttpAttachment<'_>>,
    components: &BTreeMap<&SourceName, CompiledComponentDeclaration>,
) -> oas3::Spec {
    let mut paths = oas3::Map::new();
    for attachment in attachments.values() {
        let identity = attachment.registered_operation;
        let Some(compiled) = operations
            .values()
            .find(|compiled| &compiled.description.operation.operation == identity)
        else {
            continue;
        };
        let operation = &compiled.description;
        let path = &attachment.definition.route.path;
        let method = operation.operation.type_.http_method();
        let mut input = Value::clone(attachment.definition.input_schema);
        let mut output = components
            .get(attachment.component)
            .and_then(|component| component.operations.get(identity.as_str()))
            .and_then(|operation| {
                operation
                    .output_ports
                    .iter()
                    .find(|port| port.name == "main")
            })
            .map_or_else(|| result_schema(compiled), |port| port.schema.clone());
        // The attachment and port schemas participate in release identity.
        // Add documentation only to the OpenAPI copies.
        let input_fields = &compiled.input_fields;
        document_fields(&mut input, input_fields);
        if let Some(result) = &operation.result {
            if let Some(value) = output.pointer_mut("/items/oneOf/0/properties/value") {
                let fields = fields_of(&result.fields);
                let paths: &[&str] = match result.class {
                    ResultClass::One => &[""],
                    ResultClass::OptionalOne => &["/anyOf/0"],
                    ResultClass::BoundedList => &["/properties/rows/items"],
                    ResultClass::Page if operation.input.changes.is_some() => &[
                        "/oneOf/0/properties/item/items",
                        "/oneOf/1/properties/rows/items/properties/data",
                    ],
                    ResultClass::Page => &["/properties/item/items"],
                };
                for path in paths {
                    if let Some(row) = value.pointer_mut(path) {
                        document_fields(row, &fields);
                    }
                }
            }
        } else {
            document_fields(&mut output, input_fields);
        }
        add_route(
            &mut paths,
            path,
            method,
            identity.to_string(),
            serde_json::from_value(input).expect("published input schema"),
            serde_json::from_value(output).expect("published result schema"),
        );
    }
    document(
        manifest.package.id.as_str().to_owned(),
        manifest.package.version.as_str().to_owned(),
        paths,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::{
        GenerationInput, StatementTransactionality, derive_model, generate_described, sql_corpus,
    };
    use wamn_schema::ir::{CatalogIr, Column, Constraint, Table};

    #[test]
    fn published_schemas_accept_outcomes_and_refuse_unbounded_reads() {
        let catalog = CatalogIr::new(vec![Table::new(
            "app",
            "record",
            vec![
                Column::new("id", SqlValueType::Uuid, false, None, None),
                Column::new("code", SqlValueType::Text, false, None, None),
                Column::new("other", SqlValueType::Text, false, None, None),
                Column::new(
                    "revision",
                    SqlValueType::Int32,
                    false,
                    Some("1".into()),
                    None,
                ),
                Column::new(
                    "created_at",
                    SqlValueType::Timestamptz,
                    false,
                    Some("CURRENT_TIMESTAMP".into()),
                    None,
                ),
            ],
            vec![
                Constraint::primary_key("record_pkey", ["id"]).unwrap(),
                Constraint::unique("record_code_key", ["code"]).unwrap(),
                Constraint::unique("record_other_key", ["other"]).unwrap(),
            ],
            Vec::new(),
        )]);
        let authored = serde_json::to_vec(&json!({
            "package": {"id": "example", "version": "1.0.0"},
            "models": {"record": {
                "schema": "app", "table": "record", "owner": "example",
                "default_sort": {"field": "created_at", "direction": "ascending"},
                "audit_log": {"columns": ["created_at"], "retention": "unlimited"},
                "field_text": {"code": {"label": "Record code", "description": "External record code."}},
                "server_owned_fields": ["revision"],
                "operations": {"query": {
                    "permission": "record.query", "result": "page", "filters": [{"field": "code"}]
                }, "update": {"permission": "record.update", "writable_fields": ["code", "other"], "revision_field": "revision", "result": "one"}}
            }},
            "connections": {}, "components": {"data": {}}
        })).unwrap();
        let mut manifest = PackageManifest::parse_authored(&authored).unwrap();
        derive_model(&catalog, &mut manifest, &[], &[]).unwrap();
        let facts = StatementTransactionality::default();
        let input = GenerationInput::new(&catalog, &[], &facts);
        let corpus = sql_corpus(&input, &manifest).unwrap();
        let package = generate_described(&input, &manifest, &corpus).unwrap();
        let api: Value = serde_json::from_slice(
            package
                .files()
                .iter()
                .find(|file| file.path() == "generated/openapi.json")
                .unwrap()
                .bytes(),
        )
        .unwrap();
        let update = &api["paths"]["/record/update"]["post"];
        let properties = &update["requestBody"]["content"]["application/json"]["schema"]["items"]["properties"]
            ["change"]["properties"];
        assert_eq!(properties["code"]["title"], "Record code");
        assert_eq!(properties["code"]["description"], "External record code.");
        let query = &api["paths"]["/record/query"]["get"];
        let rows = &query["responses"]["200"]["content"]["application/json"]["schema"]["items"]["oneOf"]
            [0]["properties"]["value"]["oneOf"][0]["properties"]["item"]["items"]["properties"];
        assert_eq!(rows["code"]["title"], "Record code");
        assert_eq!(rows["created_at"]["title"], "created at");
        let mut duplicate = serde_json::to_value(&manifest).unwrap();
        duplicate["routes"]["operations"] = json!({
            "record.query": {"id": "record-http", "path": "/record/query"},
            "record.update": {"id": "record-http", "path": "/record/update"}
        });
        let duplicate =
            PackageManifest::from_slice(&serde_json::to_vec(&duplicate).unwrap()).unwrap();
        let duplicate_corpus = sql_corpus(&input, &duplicate).unwrap();
        assert!(generate_described(&input, &duplicate, &duplicate_corpus).is_err());

        let attachments: BTreeMap<String, wamn_package::ServingAttachment> =
            serde_json::from_slice(
                package
                    .files()
                    .iter()
                    .find(|file| file.path() == ATTACHMENTS)
                    .unwrap()
                    .bytes(),
            )
            .unwrap();
        for attachment in attachments.values().filter(|attachment| {
            attachment.registered_operation.as_ref()
                == Some(&package.operations["record.query"].operation.operation)
        }) {
            let schema = attachment.definition["input-schema"].clone();
            let mut compiler = boon::Compiler::new();
            compiler.set_default_draft(boon::Draft::V2020_12);
            compiler.add_resource("mem://input.json", schema).unwrap();
            let mut schemas = boon::Schemas::new();
            let input = compiler.compile("mem://input.json", &mut schemas).unwrap();
            assert!(schemas.validate(&json!([{"limit": 100}]), input).is_ok());
            assert!(
                schemas
                    .validate(
                        &json!([{"changes": {"cursor": "start", "limit": 100}}]),
                        input
                    )
                    .is_ok()
            );
            for invalid in [
                json!([{"limit": 101}]),
                json!([{"changes": {"limit": 101}}]),
            ] {
                assert!(schemas.validate(&invalid, input).is_err());
            }
        }
        let declarations: BTreeMap<
            String,
            wamn_package::manifest::deploy::CompiledComponentDeclaration,
        > = serde_json::from_slice(
            package
                .files()
                .iter()
                .find(|file| file.path() == COMPONENTS)
                .unwrap()
                .bytes(),
        )
        .unwrap();
        for declaration in declarations.values() {
            for (identity, operation) in &declaration.operations {
                for port in &operation.output_ports {
                    let mut compiler = boon::Compiler::new();
                    compiler.set_default_draft(boon::Draft::V2020_12);
                    compiler
                        .add_resource("mem://output.json", port.schema.clone())
                        .unwrap();
                    let mut schemas = boon::Schemas::new();
                    let output = compiler.compile("mem://output.json", &mut schemas).unwrap();
                    if identity
                        == package.operations["record.update"]
                            .operation
                            .operation
                            .as_str()
                    {
                        assert!(schemas.validate(&json!([{"request_id": "r", "error": {"code": "concurrency_conflict", "detail": {"expected_row_version": 1, "observed_row_version": 2}}}]), output).is_ok());
                        assert!(schemas.validate(&json!([{"request_id": "r", "error": {"code": "concurrency_conflict", "detail": {"expected_row_version": "1", "observed_row_version": "2"}}}]), output).is_err());
                        for constraint in ["record_code_key", "record_other_key"] {
                            assert!(schemas.validate(&json!([{"request_id": "r", "error": {"code": "unique_violation", "detail": {"constraint": constraint, "field": "code"}}}]), output).is_ok());
                        }
                    } else {
                        assert!(
                        schemas
                            .validate(
                                &json!([{"value": {"item": [], "next_cursor": null, "cursor": "start"}}]),
                                output
                            )
                            .is_ok()
                    );
                        assert!(schemas.validate(&json!([{"error": {"code": "invalid_input", "detail": {"field": "limit"}}}]), output).is_ok());
                        assert!(
                            schemas
                                .validate(
                                    &json!([{"error": {"code": "invalid_input", "detail": {}}}]),
                                    output
                                )
                                .is_err()
                        );
                    }
                }
            }
        }
        let mut routed = manifest.clone();
        for local in package.operations.keys() {
            let (module, action) = local.as_str().split_once('.').unwrap();
            let id = wamn_routes::route_attachment_id("", module, action);
            let attachment = &attachments[id.as_str()];
            let name = attachment.definition["input-schema"]["items"]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .next()
                .unwrap();
            routed.routes.operations.insert(
                local.clone(),
                wamn_package::manifest::HttpExposure {
                    id,
                    path: format!("/record/{{{name}}}"),
                },
            );
        }
        let routed_package = generate_described(&input, &routed, &corpus).unwrap();
        let api: Value = serde_json::from_slice(
            routed_package
                .files()
                .iter()
                .find(|file| file.path() == "generated/openapi.json")
                .unwrap()
                .bytes(),
        )
        .unwrap();
        for (path, methods) in api["paths"].as_object().unwrap() {
            for method in methods.as_object().unwrap().values() {
                let parameters = method["parameters"].as_array().unwrap();
                for name in path
                    .split('{')
                    .skip(1)
                    .map(|part| part.split_once('}').unwrap().0)
                {
                    let parameter = parameters
                        .iter()
                        .find(|parameter| parameter["name"] == name)
                        .unwrap();
                    assert!(parameter["required"].as_bool().unwrap());
                    assert_eq!(parameter["in"], "path");
                    assert!(parameter.get("schema").is_some());
                    assert!(
                        !parameters.iter().any(
                            |parameter| parameter["name"] == name && parameter["in"] == "query"
                        )
                    );
                }
            }
        }
    }
}
