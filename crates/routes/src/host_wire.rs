//! Serialized values of the native host routes.

use schemars::JsonSchema;
use schemars::r#gen::{SchemaGenerator, SchemaSettings};
use schemars::schema::Schema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wamn_registry::{EnvName, ProjectId};

use crate::{HostAttachment, HostOperation};

mod refusals;
mod types;

pub use refusals::DeclaredRefusal;
pub use types::*;

/// Decode the single request element against the attachment's envelope rules.
pub fn request_element(
    payload: Value,
    attachment: &HostAttachment,
) -> Option<(Option<Value>, Value)> {
    let Value::Array(elements) = payload else {
        return None;
    };
    let [mut element] = <[Value; 1]>::try_from(elements).ok()?;
    let read = attachment.method() == "GET";
    // File handlers report invalid fields as declared refusals.
    if attachment.route.operation.is_file_json() {
        if read {
            return Some((None, element));
        }
        let request_id = element
            .get_mut("request_id")
            .map_or(Value::Null, Value::take);
        let value = element.get_mut("value").map_or(Value::Null, Value::take);
        return Some((Some(request_id), value));
    }
    let Value::Object(mut element) = element else {
        return None;
    };
    if read {
        return Some((None, Value::Object(element)));
    }
    let Some(Value::String(request_id)) = element.remove("request_id") else {
        return None;
    };
    let value = element
        .remove("value")
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    let valid_value = value.is_object()
        || (attachment.route.operation == HostOperation::AppDefault && value.is_null());
    (element.is_empty() && !request_id.is_empty() && valid_value)
        .then_some((Some(Value::String(request_id)), value))
}

/// Encode one native operation outcome. Write outcomes echo the request ID.
pub fn outcome_element(request_id: Option<Value>, result: Result<Value, Value>) -> Value {
    let mut element = serde_json::Map::new();
    if let Some(request_id) = request_id {
        element.insert("request_id".to_owned(), request_id);
    }
    match result {
        Ok(result) => element.insert("value".to_owned(), result),
        Err(error) => element.insert("error".to_owned(), error),
    };
    Value::Array(vec![Value::Object(element)])
}

pub(super) fn schemas<I: JsonSchema, O: JsonSchema>() -> (Value, Value) {
    (schema::<I>(), schema::<O>())
}

const ENV_FILE_REF: &str = "#/components/schemas/EnvFile";

pub(super) fn env_file_schema(_: &mut SchemaGenerator) -> Schema {
    Schema::new_ref(ENV_FILE_REF.into())
}

pub(super) fn env_file_components() -> serde_json::Map<String, Value> {
    let mut document: Value = serde_json::from_str(include_str!("../../env/env.schema.json"))
        .expect("generated environment JSON Schema parses");
    let root = document
        .as_object_mut()
        .expect("environment schema is an object");
    root.remove("$schema");
    let Value::Object(mut schemas) = root
        .remove("definitions")
        .expect("environment schema definitions")
    else {
        panic!("environment schema definitions are an object");
    };
    schemas.insert("EnvFile".into(), document);
    for schema in schemas.values_mut() {
        rewrite_env_file_refs(schema);
    }
    schemas
}

fn rewrite_env_file_refs(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get_mut("$ref")
                && let Some(name) = reference.strip_prefix("#/definitions/")
            {
                *reference = format!("#/components/schemas/{name}");
            }
            object.values_mut().for_each(rewrite_env_file_refs);
        }
        Value::Array(items) => items.iter_mut().for_each(rewrite_env_file_refs),
        _ => {}
    }
}

pub(super) fn schema<T: JsonSchema>() -> Value {
    let mut settings = SchemaSettings::draft07();
    settings.inline_subschemas = true;
    let mut schema = serde_json::to_value(T::json_schema(&mut settings.into_generator()))
        .expect("native JSON Schema serializes");
    openapi_schema(&mut schema);
    schema
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

fn nullable<T: JsonSchema>(generator: &mut SchemaGenerator) -> Schema {
    Option::<T>::json_schema(generator)
}

fn openapi_schema(schema: &mut Value) {
    // Represent unrestricted JSON as an empty schema for OpenAPI clients.
    if *schema == Value::Bool(true) {
        *schema = json!({});
    }
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    if object.get("type").is_some_and(|schema_type| {
        schema_type == "integer"
            || schema_type
                .as_array()
                .is_some_and(|types| types.iter().any(|item| item == "integer"))
    }) {
        object.remove("format");
    }
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        for child in properties.values_mut() {
            openapi_schema(child);
        }
    }
    if let Some(items) = object.get_mut("items") {
        openapi_schema(items);
    }
    for keyword in ["oneOf", "anyOf", "allOf"] {
        if let Some(variants) = object.get_mut(keyword).and_then(Value::as_array_mut) {
            for variant in variants {
                openapi_schema(variant);
            }
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectCreateRequest {
    #[schemars(title = "Project name")]
    pub project: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectRequest {
    #[schemars(with = "String")]
    pub project: ProjectId,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvRequest {
    #[schemars(with = "String")]
    pub project: ProjectId,
    #[schemars(with = "String")]
    pub env: EnvName,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectCreated {
    #[schemars(with = "String")]
    pub project: ProjectId,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectStatus {
    #[schemars(with = "String")]
    pub project: ProjectId,
    pub status: &'static str,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvStatus {
    #[schemars(with = "String")]
    pub project: ProjectId,
    #[schemars(with = "String")]
    pub env: EnvName,
    pub status: &'static str,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionTest {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub error: Option<String>,
}

/// The project's connection summary with its route coordinates.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionSummary {
    pub id: String,
    pub name: String,
    pub org: String,
    pub project: String,
    pub env: String,
    pub integration_type: String,
    pub auth_type: String,
    #[schemars(schema_with = "nullable::<String>")]
    pub external_system_id: Option<String>,
    pub target_id: String,
    #[schemars(schema_with = "nullable::<String>")]
    pub resource_key: Option<String>,
    #[schemars(schema_with = "nullable::<String>")]
    pub authority: Option<String>,
    pub active_generation: i64,
    pub service_principal_id: String,
    pub status: String,
    pub parameters: Value,
    #[schemars(schema_with = "nullable::<String>")]
    pub credential_created_at: Option<String>,
    #[schemars(schema_with = "nullable::<String>")]
    pub credential_created_by: Option<String>,
    #[schemars(schema_with = "nullable::<String>")]
    pub refresh_status: Option<String>,
    #[schemars(schema_with = "nullable::<String>")]
    pub expires_at: Option<String>,
    pub versions: Vec<i32>,
    pub deprecated_fields: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionGetResult {
    #[serde(flatten)]
    pub connection: ConnectionSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub redirect_uri: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionEvent {
    pub id: String,
    pub generation: i64,
    pub principal_id: String,
    pub occurred_at: String,
    pub event_type: String,
    pub outcome: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionEventsResult {
    pub events: Vec<ConnectionEvent>,
    #[schemars(schema_with = "nullable::<String>")]
    pub next_before: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionEventsRequest {
    #[schemars(with = "String")]
    pub project: wamn_registry::ProjectId,
    #[schemars(with = "String")]
    pub env: wamn_registry::EnvName,
    pub name: String,
    #[serde(default, deserialize_with = "present")]
    #[schemars(with = "String")]
    pub before: Option<String>,
}
