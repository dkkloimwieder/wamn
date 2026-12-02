//! The route input schema of one generated CRUD operation.
//!
//! A route states what a caller may send before the operation reads it. For a
//! generated operation that statement is its input contract, so the schema is
//! derived here from the compiled request facts. Final publication documents
//! carry that schema inline for routes and component ports.

use serde_json::{Map, Value, json};

use super::client_fields::{FieldIr, FieldType};
use crate::openapi::scalar;
use wamn_package::operation_contract::{
    FilterBinding, InputDeclaration, Omitted, QuerySort, WritableInput,
};

use wamn_package::manifest::ENVELOPE;
use wamn_scalar::SqlValueType;

/// The route input schema of one generated operation, from its input contract.
pub(super) fn route_input_schema(contract: &InputDeclaration, fields: &[FieldIr]) -> Value {
    let mut request_element_schema = ObjectSchema::default();
    for name in contract.scalar_inputs.keys() {
        // The input contract appends its scalar fields after the writable fields.
        let field = fields
            .iter()
            .rfind(|field| field.path == *name)
            .expect("the compiled input includes every scalar field");
        let FieldType::Scalar(ty) = field.ty else {
            unreachable!("compiled scalar input {name} must have a scalar type");
        };
        request_element_schema.insert(
            name,
            present(scalar(ty), ty, field.required),
            field.required,
        );
    }
    for writable in contract.writable_fields.iter().flatten() {
        let required = writable.omitted == Omitted::InvalidInput;
        let schema = present(nullable(writable), writable.ty, required);
        match writable.path.split_once('.') {
            Some((group, name)) => request_element_schema
                .group(group)
                .insert(name, schema, required),
            None => request_element_schema.insert(&writable.path, schema, required),
        }
    }
    let mut filter = ObjectSchema::default();
    for declared in contract.filters.iter().flatten() {
        let mut value = scalar(declared.ty);
        if let Some(values) = &declared.values {
            value["enum"] = json!(values);
        }
        let mut schema = match declared.binding {
            FilterBinding::Range => json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {"min": value, "max": value},
            }),
            FilterBinding::Boolean => json!({"type": "boolean"}),
            FilterBinding::List => json!({"type": "array", "items": value}),
        };
        if declared.required {
            schema["required"] = json!(["min"]);
        }
        filter.insert(
            &declared.field,
            schema,
            declared.required && declared.default.is_none(),
        );
    }
    if !filter.properties.is_empty() {
        let required = !filter.required.is_empty();
        request_element_schema.insert("filter", filter.into_value(), required);
    }
    // A search is one string, and an empty one would match every row.
    if contract.search.is_some() {
        request_element_schema.insert("search", json!({"type": "string", "minLength": 1}), false);
    }
    if let Some(sort) = contract.sort.as_ref().and_then(QuerySort::declared) {
        request_element_schema.insert(
            "sort",
            json!({
                "type": "object",
                "required": ["field", "direction"],
                "additionalProperties": false,
                "properties": {
                    "field": {"enum": sort.fields},
                    "direction": {"enum": sort.directions},
                },
            }),
            false,
        );
    }
    // The cursor is an opaque token the previous page returned.
    if contract.pagination.is_some() {
        request_element_schema.insert("cursor", json!({"type": "string", "minLength": 1}), false);
    }
    if let Some(limit) = &contract.limit {
        request_element_schema.insert(
            "limit",
            json!({"type": "integer", "minimum": limit.minimum, "maximum": limit.maximum}),
            false,
        );
    }
    // The changes part reads the changes since its cursor in place of a page.
    if let Some(changes) = &contract.changes {
        request_element_schema.insert(
            "changes",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "cursor": {"type": "string", "minLength": 1},
                    "limit": {
                        "type": "integer",
                        "minimum": changes.limit.minimum,
                        "maximum": changes.limit.maximum,
                    },
                },
            }),
            false,
        );
    }
    json!({
        "type": "array",
        "minItems": ENVELOPE.minimum,
        "maxItems": ENVELOPE.maximum,
        "items": request_element_schema.into_value(),
    })
}

/// One closed object: its properties and the ones a caller must send.
#[derive(Default)]
struct ObjectSchema {
    properties: Map<String, Value>,
    required: Vec<String>,
    groups: Vec<(String, Self)>,
}

impl ObjectSchema {
    fn insert(&mut self, name: &str, schema: Value, required: bool) {
        self.properties.insert(name.to_owned(), schema);
        if required {
            self.required.push(name.to_owned());
        }
    }

    fn group(&mut self, name: &str) -> &mut Self {
        let index = self
            .groups
            .iter()
            .position(|(group, _)| group == name)
            .unwrap_or_else(|| {
                self.groups.push((name.to_owned(), Self::default()));
                self.groups.len() - 1
            });
        &mut self.groups[index].1
    }

    fn into_value(mut self) -> Value {
        for (name, group) in std::mem::take(&mut self.groups) {
            self.insert(&name, group.into_value(), true);
        }
        let mut schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": self.properties,
        });
        if !self.required.is_empty() {
            schema["required"] = json!(self.required);
        }
        schema
    }
}

/// The JSON form of one contract type, as the generated operation reads it.
/// A required free-text input is not empty.
fn present(mut schema: Value, ty: SqlValueType, required: bool) -> Value {
    if required && ty == SqlValueType::Text && schema.get("enum").is_none() {
        schema["minLength"] = json!(1);
    }
    schema
}

/// A writable field admits null at the route, and its contract states what an
/// explicit null means to the operation.
fn nullable(writable: &WritableInput) -> Value {
    let mut schema = scalar(writable.ty);
    if let Some(single) = schema.get("type").cloned() {
        schema["type"] = json!([single, "null"]);
    }
    if let Some(values) = &writable.values {
        schema["enum"] = Value::Array(
            values
                .iter()
                .map(|value| json!(value))
                .chain([Value::Null])
                .collect(),
        );
    }
    schema["x-wamn-explicit-null"] = json!(writable.explicit_null.as_str());
    schema
}
